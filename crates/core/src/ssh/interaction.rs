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

impl AuthenticationPrompt {
    /// Whether the server asks for the account's password, and not for a one-time or new one.
    /// Servers word this freely, so an unfamiliar prompt counts as something else.
    pub fn asks_for_password(&self) -> bool {
        const PASSWORD: [&str; 9] = [
            "password",
            "passwort",
            "mot de passe",
            "contraseña",
            "密码",
            "密碼",
            "パスワード",
            "암호",
            "비밀번호",
        ];
        const ANOTHER: [&str; 10] = [
            "time", "onetime", "otp", "oath", "token", "code", "pin", "factor", "new", "retype",
        ];
        let prompt = self.prompt.to_lowercase();
        !self.echo
            && PASSWORD.iter().any(|word| prompt.contains(word))
            && !prompt
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| ANOTHER.contains(&word))
    }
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

    /// Called when the answers to a challenge are ready to send, also when the core answered it
    /// with a known password. The server may take minutes from here, for example until a person
    /// approves the login on a phone.
    fn authentication_answered(&self) {}
}
