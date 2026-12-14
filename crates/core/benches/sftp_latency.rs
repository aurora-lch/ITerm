//! Connection-setup and SFTP transfer benchmark over a simulated network path.
//!
//! The client connects to the in-memory test server through a loopback proxy
//! that delays every byte by half the configured round-trip time in each
//! direction, optionally after serializing it at a fixed link rate. Results
//! therefore include the protocol's real round trips, windows and pipelining.
//!
//! The server keeps files in memory and offers no `limits@openssh.com` or
//! `fsync@openssh.com` extension, so server disk speed and fsync are not
//! measured, and uploads use the client's fallback write size. Packet loss and
//! TCP congestion control are not modeled. Use `--mbit` to add a link rate.
//!
//! ```sh
//! cargo bench -p core --bench sftp_latency -- --rtt 0,10,50,100 --size-mib 8 --runs 3
//! ```

#[path = "../tests/support/sftp_server.rs"]
mod support;

use std::{error::Error, path::Path, process, time::Duration};

use iterm_core::{
    session::SessionManager,
    sftp::{self, DownloadOutcome, DownloadStart, Overwrite, UploadLayout, UploadStart},
    ssh::{Authentication, SshConfig, SshConnection},
};
use support::{Behavior, TestServer};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    runtime::{Builder, Runtime},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};

type BenchResult<T> = Result<T, Box<dyn Error>>;

const USAGE: &str = "\
Usage: cargo bench -p core --bench sftp_latency -- [OPTIONS]

  --rtt LIST       Comma-separated round-trip times in ms (default 0,10,50,100)
  --size-mib N     Transfer size in MiB (default 8)
  --runs N         Runs per measurement; the median is reported (default 3)
  --mbit N         Link rate in Mbit/s in each direction (default: unlimited)
  --layout NAME    Resumable upload layout: v1 or v2 (default: current)
  --ops LIST       Subset of: connect,reuse,open_sftp,upload_resumable,
                   upload_file,download_resumable,download_file (default: all)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Connect,
    Reuse,
    OpenSftp,
    UploadResumable,
    UploadFile,
    DownloadResumable,
    DownloadFile,
}

impl Operation {
    const ALL: [Self; 7] = [
        Self::Connect,
        Self::Reuse,
        Self::OpenSftp,
        Self::UploadResumable,
        Self::UploadFile,
        Self::DownloadResumable,
        Self::DownloadFile,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Reuse => "reuse",
            Self::OpenSftp => "open_sftp",
            Self::UploadResumable => "upload_resumable",
            Self::UploadFile => "upload_file",
            Self::DownloadResumable => "download_resumable",
            Self::DownloadFile => "download_file",
        }
    }

    fn is_transfer(self) -> bool {
        matches!(
            self,
            Self::UploadResumable | Self::UploadFile | Self::DownloadResumable | Self::DownloadFile
        )
    }
}

struct Options {
    rtts: Vec<u64>,
    size: usize,
    runs: usize,
    mbit: Option<f64>,
    operations: Vec<Operation>,
    layout: UploadLayout,
}

impl Options {
    fn parse() -> BenchResult<Self> {
        let mut options = Self {
            rtts: vec![0, 10, 50, 100],
            size: 8 << 20,
            runs: 3,
            mbit: None,
            operations: Operation::ALL.to_vec(),
            layout: UploadLayout::CURRENT,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                // Cargo passes `--bench` to every benchmark binary.
                "--bench" => {}
                "-h" | "--help" => {
                    println!("{USAGE}");
                    process::exit(0);
                }
                "--rtt" => {
                    options.rtts = value()?
                        .split(',')
                        .map(str::parse)
                        .collect::<Result<_, _>>()?;
                }
                "--size-mib" => options.size = value()?.parse::<usize>()? << 20,
                "--runs" => options.runs = value()?.parse()?,
                "--mbit" => options.mbit = Some(value()?.parse()?),
                "--layout" => {
                    options.layout = match value()?.as_str() {
                        "v1" => UploadLayout::V1,
                        "v2" => UploadLayout::V2,
                        other => return Err(format!("unknown layout {other:?}").into()),
                    };
                }
                "--ops" => {
                    options.operations = value()?
                        .split(',')
                        .map(|name| {
                            Operation::ALL
                                .into_iter()
                                .find(|operation| operation.name() == name)
                                .ok_or_else(|| format!("unknown operation {name:?}"))
                        })
                        .collect::<Result<_, _>>()?;
                }
                other => return Err(format!("unknown argument {other:?}\n\n{USAGE}").into()),
            }
        }
        if options.rtts.is_empty() || options.runs == 0 || options.size == 0 {
            return Err("--rtt, --runs and --size-mib must be nonempty and nonzero".into());
        }
        if options
            .mbit
            .is_some_and(|rate| !rate.is_finite() || rate <= 0.0)
        {
            return Err("--mbit must be positive".into());
        }
        Ok(options)
    }
}

/// One direction of the simulated path.
#[derive(Clone, Copy)]
struct Link {
    one_way: Duration,
    bytes_per_second: Option<f64>,
}

/// Forwards loopback connections to the server through two delayed pipes.
struct LatencyProxy {
    port: u16,
    task: JoinHandle<()>,
}

impl LatencyProxy {
    async fn start(target: u16, link: Link) -> BenchResult<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let Ok(server) = TcpStream::connect(("127.0.0.1", target)).await else {
                        return;
                    };
                    // Nagle's algorithm would add its own delay to small packets.
                    let _ = client.set_nodelay(true);
                    let _ = server.set_nodelay(true);
                    let (client_read, client_write) = client.into_split();
                    let (server_read, server_write) = server.into_split();
                    tokio::join!(
                        pipe(client_read, server_write, link),
                        pipe(server_read, client_write, link),
                    );
                });
            }
        });
        Ok(Self { port, task })
    }
}

impl Drop for LatencyProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Deliver bytes in order after their serialization time and propagation delay.
/// The queue is unbounded, so the proxy itself never applies backpressure.
async fn pipe(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, link: Link) {
    let (queue, mut arrivals) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let receive = async move {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(count @ 1..) = from.read(&mut buffer).await {
            if queue
                .send((Instant::now(), buffer[..count].to_vec()))
                .is_err()
            {
                break;
            }
        }
    };
    let deliver = async move {
        let mut link_free = Instant::now();
        while let Some((received, bytes)) = arrivals.recv().await {
            let mut sent = received.max(link_free);
            if let Some(rate) = link.bytes_per_second {
                sent += Duration::from_secs_f64(bytes.len() as f64 / rate);
            }
            link_free = sent;
            let arrival = sent + link.one_way;
            if arrival > Instant::now() {
                tokio::time::sleep_until(arrival).await;
            }
            if to.write_all(&bytes).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    };
    tokio::join!(receive, deliver);
}

/// Incompressible test data, so negotiated compression cannot inflate results.
fn payload(size: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 56) as u8
        })
        .collect()
}

fn password() -> Authentication {
    Authentication::Password("secret".into())
}

/// Size of the small file whose transfer time approximates the fixed per-file cost.
const SMALL_FILE: usize = 64 * 1024;

/// One file to transfer: its bytes, its local copy and its remote copy.
struct Payload<'a> {
    data: &'a [u8],
    local: &'a Path,
    remote: &'a str,
}

struct Bench<'a> {
    server: &'a TestServer,
    config: SshConfig,
    scratch: &'a Path,
    layout: UploadLayout,
}

impl Bench<'_> {
    /// Time one setup operation.
    async fn setup(
        &self,
        connection: &SshConnection,
        operation: Operation,
    ) -> BenchResult<Duration> {
        match operation {
            Operation::Connect => {
                let start = Instant::now();
                let fresh = SshConnection::connect(self.config.clone(), password()).await?;
                let elapsed = start.elapsed();
                fresh.disconnect().await?;
                Ok(elapsed)
            }
            Operation::Reuse => {
                let manager = SessionManager::new();
                let first = manager.connect(self.config.clone(), password()).await?;
                let start = Instant::now();
                let second = manager.connect(self.config.clone(), password()).await?;
                let elapsed = start.elapsed();
                if first.id() != second.id() {
                    return Err("the manager opened a new connection instead of reusing".into());
                }
                drop((first, second));
                manager.shutdown().await;
                Ok(elapsed)
            }
            Operation::OpenSftp => {
                let start = Instant::now();
                let session = connection.open_sftp().await?;
                let elapsed = start.elapsed();
                session.close().await?;
                Ok(elapsed)
            }
            _ => unreachable!("{} is a transfer", operation.name()),
        }
    }

    /// Time one transfer. Opening its SFTP channel is not included.
    async fn transfer(
        &self,
        connection: &SshConnection,
        operation: Operation,
        payload: &Payload<'_>,
        run: usize,
    ) -> BenchResult<Duration> {
        let size = payload.data.len() as u64;
        let tag = format!("{}-{run}-{size}", operation.name());
        match operation {
            Operation::UploadResumable => {
                let remote = format!("/{tag}");
                let upload = connection.open_upload().await?;
                let start = Instant::now();
                let bytes = upload
                    .upload_resumable(
                        payload.local,
                        format!("/.partial-{tag}"),
                        &remote,
                        self.layout,
                        UploadStart::Create,
                        |_, _| Ok(()),
                    )
                    .await?;
                let elapsed = start.elapsed();
                self.check_uploaded(payload, &remote, bytes)?;
                Ok(elapsed)
            }
            Operation::UploadFile => {
                let remote = format!("/{tag}");
                let session = connection.open_sftp().await?;
                let start = Instant::now();
                let bytes =
                    sftp::upload_file(&session, payload.local, remote.clone(), Overwrite::Deny)
                        .await?;
                let elapsed = start.elapsed();
                session.close().await?;
                self.check_uploaded(payload, &remote, bytes)?;
                Ok(elapsed)
            }
            Operation::DownloadResumable => {
                let local = self.scratch.join(&tag);
                let mut partial = tokio::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&local)
                    .await?;
                let session = connection.open_sftp().await?;
                // Keep the sender alive: the transfer must never observe a pause.
                let (_pause, paused) = watch::channel(false);
                let start = Instant::now();
                let outcome = sftp::download_resumable(
                    session,
                    payload.remote,
                    &mut partial,
                    DownloadStart::Create,
                    paused,
                    |_, _| {},
                    |_| Ok(()),
                )
                .await?;
                let elapsed = start.elapsed();
                if outcome != DownloadOutcome::Complete(size) {
                    return Err(format!("unexpected download outcome {outcome:?}").into());
                }
                drop(partial);
                check_downloaded(payload, &local).await?;
                Ok(elapsed)
            }
            Operation::DownloadFile => {
                let local = self.scratch.join(&tag);
                let session = connection.open_sftp().await?;
                let start = Instant::now();
                let bytes =
                    sftp::download_file(&session, payload.remote, &local, Overwrite::Deny).await?;
                let elapsed = start.elapsed();
                session.close().await?;
                if bytes != size {
                    return Err(format!("downloaded {bytes} of {size} bytes").into());
                }
                check_downloaded(payload, &local).await?;
                Ok(elapsed)
            }
            _ => unreachable!("{} is not a transfer", operation.name()),
        }
    }

    fn check_uploaded(&self, payload: &Payload<'_>, remote: &str, bytes: u64) -> BenchResult<()> {
        let stored = self.server.files.lock().unwrap().remove(remote);
        if bytes != payload.data.len() as u64 || stored.as_deref() != Some(payload.data) {
            return Err(format!("upload to {remote} does not match the source").into());
        }
        Ok(())
    }
}

async fn check_downloaded(payload: &Payload<'_>, local: &Path) -> BenchResult<()> {
    let stored = tokio::fs::read(local).await?;
    tokio::fs::remove_file(local).await?;
    if stored != payload.data {
        return Err(format!("download to {} does not match the source", local.display()).into());
    }
    Ok(())
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

/// Medians for one operation at one round-trip time.
#[derive(Clone, Copy)]
enum Measurement {
    Setup(Duration),
    Transfer {
        /// Time for the small file: approximately the fixed per-file round trips.
        small: Duration,
        /// Time for the full-size file.
        large: Duration,
    },
}

/// Derived figures for a transfer of `size` bytes.
struct Rates {
    effective: f64,
    fixed: Duration,
    steady: Option<f64>,
}

impl Rates {
    fn new(small: Duration, large: Duration, size: usize) -> Self {
        let streamed = size.saturating_sub(SMALL_FILE) as f64;
        let extra = large.saturating_sub(small).as_secs_f64();
        Self {
            effective: size as f64 / large.as_secs_f64(),
            fixed: small,
            steady: (extra > 0.0 && streamed > 0.0).then(|| streamed / extra),
        }
    }
}

fn megabytes(bytes_per_second: f64) -> String {
    format!("{:.1} MB/s", bytes_per_second / 1e6)
}

fn milliseconds(elapsed: Duration) -> String {
    format!("{:.1} ms", elapsed.as_secs_f64() * 1e3)
}

fn in_flight(rates: &Rates, rtt: u64) -> String {
    match rates.steady {
        Some(rate) if rtt > 0 => format!("{:.0} KiB", rate * rtt as f64 / 1e3 / 1024.0),
        _ => "n/a".into(),
    }
}

fn measure(
    client: &Runtime,
    network: &Runtime,
    options: &Options,
    server: &TestServer,
    payloads: &[Payload<'_>; 2],
    scratch: &Path,
    rtt: u64,
) -> BenchResult<Vec<Measurement>> {
    let link = Link {
        one_way: Duration::from_millis(rtt) / 2,
        bytes_per_second: options.mbit.map(|rate| rate * 1e6 / 8.0),
    };
    let proxy = network.block_on(LatencyProxy::start(server.config().port, link))?;
    let mut config = server.config();
    config.port = proxy.port;
    // Setup over a slow path must not be cut short by the test fixture's deadline.
    config.connect_timeout = Duration::from_secs(60);
    let bench = Bench {
        server,
        config,
        scratch,
        layout: options.layout,
    };
    let size = payloads[1].data.len();
    client.block_on(async {
        let connection = SshConnection::connect(bench.config.clone(), password()).await?;
        let mut results = Vec::new();
        for &operation in &options.operations {
            if operation.is_transfer() {
                let (mut small, mut large) = (Vec::new(), Vec::new());
                for run in 0..options.runs {
                    small.push(
                        bench
                            .transfer(&connection, operation, &payloads[0], run)
                            .await?,
                    );
                    large.push(
                        bench
                            .transfer(&connection, operation, &payloads[1], run)
                            .await?,
                    );
                }
                let (small, large) = (median(small), median(large));
                let rates = Rates::new(small, large, size);
                println!(
                    "  {:<20} {:>11} effective  {:>11} steady  {:>9} per file  {:>9} in flight",
                    operation.name(),
                    megabytes(rates.effective),
                    rates.steady.map_or_else(|| "n/a".into(), megabytes),
                    milliseconds(rates.fixed),
                    in_flight(&rates, rtt),
                );
                results.push(Measurement::Transfer { small, large });
            } else {
                let mut samples = Vec::new();
                for _ in 0..options.runs {
                    samples.push(bench.setup(&connection, operation).await?);
                }
                let elapsed = median(samples);
                println!("  {:<20} {:>11}", operation.name(), milliseconds(elapsed));
                results.push(Measurement::Setup(elapsed));
            }
        }
        connection.disconnect().await?;
        Ok(results)
    })
}

/// Print one Markdown table with a row per selected operation and a column per RTT.
fn print_table(
    title: &str,
    options: &Options,
    table: &[Vec<Measurement>],
    cell: impl Fn(Measurement, u64) -> Option<String>,
) {
    let rows: Vec<_> = options
        .operations
        .iter()
        .enumerate()
        .filter(|&(index, _)| cell(table[0][index], options.rtts[0]).is_some())
        .collect();
    if rows.is_empty() {
        return;
    }
    println!("\n{title}\n");
    print!("| operation |");
    for rtt in &options.rtts {
        print!(" {rtt} ms |");
    }
    print!("\n|---|");
    for _ in &options.rtts {
        print!("---:|");
    }
    println!();
    for (index, operation) in rows {
        print!("| {} |", operation.name());
        for (measurements, &rtt) in table.iter().zip(&options.rtts) {
            print!(" {} |", cell(measurements[index], rtt).unwrap_or_default());
        }
        println!();
    }
}

fn main() -> BenchResult<()> {
    let options = Options::parse()?;
    if options.size <= SMALL_FILE {
        return Err("--size-mib must exceed the 64 KiB per-file probe".into());
    }
    // The server and proxy get their own threads so client work does not delay them.
    let network = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let client = Builder::new_multi_thread().enable_all().build()?;
    let server = network.block_on(TestServer::start(Behavior::Normal));

    let data = payload(options.size);
    let scratch = tempfile::tempdir()?;
    let (small_local, large_local) = (
        scratch.path().join("source-small"),
        scratch.path().join("source"),
    );
    std::fs::write(&small_local, &data[..SMALL_FILE])?;
    std::fs::write(&large_local, &data)?;
    {
        let mut files = server.files.lock().unwrap();
        files.insert("/source-small".into(), data[..SMALL_FILE].to_vec());
        files.insert("/source".into(), data.clone());
    }
    let payloads = [
        Payload {
            data: &data[..SMALL_FILE],
            local: &small_local,
            remote: "/source-small",
        },
        Payload {
            data: &data,
            local: &large_local,
            remote: "/source",
        },
    ];

    let rate = options
        .mbit
        .map_or_else(|| "unlimited".into(), |rate| format!("{rate} Mbit/s"));
    println!(
        "SFTP latency benchmark: {} MiB files, median of {} runs, link rate {rate}, \
         resumable upload layout {:?}",
        options.size >> 20,
        options.runs,
        options.layout
    );
    println!(
        "MB/s is 10^6 bytes per second. \"Per file\" is the time for a 64 KiB file, about the \
         fixed round trips of one transfer; \"steady\" excludes it; \"in flight\" is steady \
         rate x RTT. Proxy timers add up to 1 ms per direction.\n"
    );

    let mut table = Vec::new();
    for &rtt in &options.rtts {
        println!("RTT {rtt} ms");
        table.push(measure(
            &client,
            &network,
            &options,
            &server,
            &payloads,
            scratch.path(),
            rtt,
        )?);
        println!();
    }

    let size = options.size;
    let transfer = |measurement| match measurement {
        Measurement::Transfer { small, large } => Some(Rates::new(small, large, size)),
        Measurement::Setup(_) => None,
    };
    print_table(
        "Setup latency",
        &options,
        &table,
        |measurement, _| match measurement {
            Measurement::Setup(elapsed) => Some(milliseconds(elapsed)),
            Measurement::Transfer { .. } => None,
        },
    );
    print_table(
        &format!("Effective throughput ({} MiB file)", size >> 20),
        &options,
        &table,
        |measurement, _| transfer(measurement).map(|rates| megabytes(rates.effective)),
    );
    print_table(
        "Steady-state throughput",
        &options,
        &table,
        |measurement, _| {
            transfer(measurement).map(|rates| rates.steady.map_or_else(|| "n/a".into(), megabytes))
        },
    );
    print_table(
        "Bytes in flight (steady rate x RTT)",
        &options,
        &table,
        |measurement, rtt| transfer(measurement).map(|rates| in_flight(&rates, rtt)),
    );
    print_table(
        "Fixed time per file (64 KiB file)",
        &options,
        &table,
        |measurement, _| transfer(measurement).map(|rates| milliseconds(rates.fixed)),
    );
    Ok(())
}
