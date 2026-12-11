pub(crate) use iterm_files::*;

#[cfg(test)]
#[path = "../../../crates/core/tests/support/sftp_server.rs"]
pub(crate) mod server;

#[cfg(test)]
pub(crate) mod transfer_tests {
    use super::server::{Behavior, DEADLINE, TestServer};
    use crate::{
        connection::ConnectRequest,
        session::{Command, FilesSession, FilesSessionEvent, Session, SessionEvent},
    };
    use iterm_core::{
        session::SessionManager,
        ssh::{Authentication, TerminalSize},
    };
    use tokio::{runtime::Handle, time::timeout};

    pub(super) fn request(server: &TestServer) -> ConnectRequest {
        ConnectRequest {
            config: server.config(),
            auth: Authentication::Password("secret".into()),
        }
    }

    pub(crate) async fn start(server: &TestServer) -> (SessionManager, super::FilesBackend) {
        let manager = SessionManager::new();
        let backend = open(server, &manager).await;
        (manager, backend)
    }

    pub(super) async fn open(server: &TestServer, manager: &SessionManager) -> super::FilesBackend {
        let pending = FilesSession::start(&Handle::current(), manager.clone(), request(server));
        match pending.events.recv().await.unwrap() {
            FilesSessionEvent::Ready(backend) => *backend,
            FilesSessionEvent::Failed(error) => panic!("{error}"),
            _ => panic!("unexpected key prompt"),
        }
    }

    #[tokio::test]
    async fn rejected_subsystem_leaves_the_terminal_usable() {
        timeout(DEADLINE, async {
            let server = TestServer::start(Behavior::Reject).await;
            let model = crate::terminal_output::new_terminal(terminal_alacritty::TerminalSize {
                columns: 80,
                rows: 24,
            });
            let manager = SessionManager::new();
            let session = Session::start_shared(
                &Handle::current(),
                manager.clone(),
                request(&server),
                TerminalSize::default(),
                model.clone(),
            );
            assert!(matches!(
                session.events.recv().await.unwrap(),
                SessionEvent::Ready(_)
            ));
            let pending = FilesSession::start(&Handle::current(), manager, request(&server));
            let FilesSessionEvent::Failed(message) = pending.events.recv().await.unwrap() else {
                panic!("expected SFTP subsystem rejection")
            };
            assert!(message.contains("sftp"));
            session.send(Command::Write(b"hello".to_vec())).unwrap();
            loop {
                session.redraws.recv().await.unwrap();
                let text: String = model
                    .lock()
                    .content()
                    .display_iter
                    .map(|cell| cell.c)
                    .collect();
                if text.contains("hello") {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
}

#[cfg(test)]
mod lifecycle_tests;
