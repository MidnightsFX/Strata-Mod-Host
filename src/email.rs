//! Account emails: address verification and password resets, sent over SMTP.

use std::sync::{Arc, Mutex};

use lettre::message::Mailbox;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use tracing::{info, warn};

use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub body: String,
}

pub enum Mailer {
    Off,
    Smtp {
        transport: AsyncSmtpTransport<Tokio1Executor>,
        from: Mailbox,
    },
    /// Keeps messages instead of sending them, for tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Memory(Arc<Mutex<Vec<Mail>>>),
}

impl Mailer {
    pub fn from_config(config: &Config) -> Result<Mailer, String> {
        let Some(email) = &config.email else { return Ok(Mailer::Off) };
        let from: Mailbox = email.from.parse().map_err(|e| format!("[email] from {:?}: {e}", email.from))?;
        let transport = AsyncSmtpTransport::<Tokio1Executor>::from_url(&email.smtp_url)
            .map_err(|e| format!("[email] smtp_url: {e}"))?
            .build();
        Ok(Mailer::Smtp { transport, from })
    }

    /// Sends in the background; a failure is logged, because the person waiting is told to check their inbox either way.
    pub fn send(&self, to: &str, subject: &str, body: String) {
        match self {
            Mailer::Off => warn!(to, "no [email] configured, so \"{subject}\" was not sent"),
            Mailer::Memory(sent) => {
                sent.lock().unwrap().push(Mail { to: to.into(), subject: subject.into(), body });
            }
            Mailer::Smtp { transport, from } => {
                let message = match to.parse::<Mailbox>().map_err(|e| e.to_string()).and_then(|to| {
                    Message::builder().from(from.clone()).to(to).subject(subject).body(body).map_err(|e| e.to_string())
                }) {
                    Ok(m) => m,
                    Err(e) => {
                        warn!(to, "could not build \"{subject}\": {e}");
                        return;
                    }
                };
                let transport = transport.clone();
                let (to, subject) = (to.to_string(), subject.to_string());
                tokio::spawn(async move {
                    match transport.send(message).await {
                        Ok(_) => info!(to, "sent \"{subject}\""),
                        Err(e) => warn!(to, "sending \"{subject}\" failed: {e}"),
                    }
                });
            }
        }
    }
}
