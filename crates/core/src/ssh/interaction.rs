use std::{future::Future, pin::Pin};

use super::{HostKeyDecision, HostKeyPrompt};

/// Boxed futures keep the handler object-safe, so an application can supply an
/// `Arc<dyn ConnectionHandler>` backed by a UI, a channel adapter or a CLI.
pub type InteractionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticationPrompt {
    pub prompt: String,
    pub echo: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticationChallenge {
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<AuthenticationPrompt>,
}

/// Transient interaction, independent of hashable configuration/reuse identity.
/// Defaults refuse trust and cancel authentication. Never log returned answers.
pub trait ConnectionHandler: Send + Sync {
    fn confirm_host_key(&self, _key: HostKeyPrompt) -> InteractionFuture<'_, HostKeyDecision> {
        Box::pin(async { HostKeyDecision::Reject })
    }

    fn answer_authentication(
        &self,
        _challenge: AuthenticationChallenge,
    ) -> InteractionFuture<'_, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}
