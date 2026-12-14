use super::{Reader, Writer};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::thread;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        unsafe { ClosePseudoConsole(self.0) };
    }
}

pub(super) struct Session {
    console: Console,
    child: OwnedHandle,
}

pub(super) struct Shutdown(mpsc::SyncSender<()>);

impl Shutdown {
    pub(super) fn cancel(&self) {
        let _ = self.0.try_send(());
    }
    // Releasing ConPTY flushes remaining output and closes the pipe.
    pub(super) fn shell_exited(&self) {}
}

fn coord(cols: u16, rows: u16) -> COORD {
    COORD {
        X: cols as i16,
        Y: rows as i16,
    }
}

fn hresult(result: i32) -> io::Result<()> {
    if result >= 0 {
        Ok(())
    } else if result as u32 >> 16 == 0x8007 {
        Err(io::Error::from_raw_os_error(result & 0xffff))
    } else {
        Err(io::Error::other(format!(
            "ConPTY failed (HRESULT {result:#010x})"
        )))
    }
}

fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // ConPTY requires synchronous pipes. Leave both handles non-inheritable.
    if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (File::from_raw_handle(read), File::from_raw_handle(write)) })
}

fn shell() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let system = PathBuf::from(root).join("System32");
        let powershell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
        if powershell.is_file() {
            return powershell;
        }
        return std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| system.join("cmd.exe"));
    }
    std::env::var_os("ComSpec")
        .unwrap_or_else(|| "cmd.exe".into())
        .into()
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

struct Attributes(Vec<usize>);

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

fn spawn_shell(console: &Console) -> io::Result<OwnedHandle> {
    let mut bytes = 0;
    // Windows reports the required allocation size on the first call.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let list = storage.as_mut_ptr().cast();
    if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _attributes = Attributes(storage);
    // This attribute takes the HPCON value, unlike attributes that take a pointer to their value.
    if unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            console.0 as _,
            size_of::<HPCON>(),
            null_mut(),
            null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.lpAttributeList = list;
    let program = wide(shell().as_os_str());
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .map(|path| wide(path.as_os_str()));
    let mut info = PROCESS_INFORMATION::default();
    if unsafe {
        CreateProcessW(
            program.as_ptr(),
            null_mut(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT,
            null(),
            home.as_ref().map_or(null(), |dir| dir.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // CreateProcessW transfers ownership of both handles on success.
    unsafe {
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(OwnedHandle::from_raw_handle(info.hProcess))
    }
}

pub(super) fn start(cols: u16, rows: u16) -> io::Result<(Session, Reader, Writer, Shutdown)> {
    let (conin, input) = pipe()?;
    let (output, conout) = pipe()?;
    let mut drain = output.try_clone()?;
    let mut handle = 0;
    // Each tab starts at the origin. Flags=0 avoids ConPTY's optional cursor
    // inheritance handshake, including when the tab closes before its first read.
    hresult(unsafe {
        CreatePseudoConsole(
            coord(cols, rows),
            conin.as_raw_handle(),
            conout.as_raw_handle(),
            0,
            &mut handle,
        )
    })?;
    let console = Console(handle);
    drop((conin, conout));
    let (tx, rx) = mpsc::sync_channel(1);
    // Windows 10 may flush a final frame while ClosePseudoConsole blocks.
    // On explicit close keep draining even if the tab abandoned its reader.
    thread::Builder::new()
        .name("conpty-shutdown".into())
        .spawn(move || {
            let _ = rx.recv();
            let _ = io::copy(&mut drain, &mut io::sink());
        })?;
    let shutdown = Shutdown(tx);
    let child = spawn_shell(&console)?;
    Ok((
        Session { console, child },
        Box::new(Output(output)),
        Box::new(input),
        shutdown,
    ))
}

struct Output(File);

impl Read for Output {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        match self.0.read(data) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            result => result,
        }
    }
}

impl Session {
    pub(super) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        hresult(unsafe { ResizePseudoConsole(self.console.0, coord(cols, rows)) })
    }

    pub(super) fn exited(&mut self) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(self.child.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(super) fn terminate(&mut self) -> io::Result<()> {
        if unsafe { TerminateProcess(self.child.as_raw_handle(), 1) } == 0 {
            let error = io::Error::last_os_error();
            if !self.exited()? {
                return Err(error);
            }
        }
        match unsafe { WaitForSingleObject(self.child.as_raw_handle(), INFINITE) } {
            WAIT_OBJECT_0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
