//! Shared, opt-in local MTA interface. Transport configuration is server-only.
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{future::Future, path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

pub struct Message {
    pub recipient: String,
    pub sender_name: String,
    pub reply_to: Option<String>,
    pub subject: String,
    pub body: String,
}

pub trait MailService {
    fn send(&self, message: &Message) -> impl Future<Output = Result<(), &'static str>> + Send;
}

pub struct Sendmail {
    path: PathBuf,
    from: String,
}

pub fn valid_address(value: &str) -> bool {
    value.len() <= 254
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && local.len() <= 64
                && !local.starts_with('.')
                && !local.ends_with('.')
                && !local.contains("..")
                && local
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&c))
                && domain.contains('.')
                && domain.split('.').all(|part| {
                    !part.is_empty()
                        && part.len() <= 63
                        && !part.starts_with('-')
                        && !part.ends_with('-')
                        && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
        })
}

pub fn valid_header(value: &str) -> bool {
    value.len() <= 500 && !value.chars().any(char::is_control)
}

impl Sendmail {
    pub fn configured() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("ORD_SENDMAIL_PATH")?);
        let from = std::env::var("ORD_MAIL_FROM").ok()?;
        (path.is_absolute() && path.is_file() && valid_address(&from))
            .then_some(Self { path, from })
    }

    fn encode(&self, message: &Message) -> Result<String, &'static str> {
        if !valid_address(&message.recipient)
            || !valid_header(&message.subject)
            || !valid_header(&message.sender_name)
            || message.reply_to.as_ref().is_some_and(|v| !valid_address(v))
            || message.body.len() > 200_000
        {
            return Err("Invalid email message.");
        }
        // Fold encoded UTF-8 words and base64 body lines within MIME line limits.
        let encoded = |value: &str| {
            let mut words = Vec::new();
            let mut word = String::new();
            for c in value.chars() {
                if word.len() + c.len_utf8() > 42 {
                    words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&word)));
                    word.clear();
                }
                word.push(c);
            }
            words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&word)));
            words.join("\r\n ")
        };
        let body = STANDARD.encode(message.body.replace("\r\n", "\n").replace('\r', "\n"));
        let body = body
            .as_bytes()
            .chunks(76)
            .map(|line| std::str::from_utf8(line).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\r\n");
        let reply = message
            .reply_to
            .as_ref()
            .map(|v| format!("Reply-To: {v}\r\n"))
            .unwrap_or_default();
        Ok(format!(
            "From: {} <{}>\r\nTo: {}\r\n{reply}Subject: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{body}\r\n",
            encoded(&message.sender_name),
            self.from,
            message.recipient,
            encoded(&message.subject)
        ))
    }
}

impl MailService for Sendmail {
    async fn send(&self, message: &Message) -> Result<(), &'static str> {
        let bytes = self.encode(message)?;
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut child = Command::new(&self.path)
                .args(["-i", "-t"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| "Mail transport unavailable.")?;
            let mut stdin = child.stdin.take().ok_or("Mail transport unavailable.")?;
            stdin
                .write_all(bytes.as_bytes())
                .await
                .map_err(|_| "Mail delivery failed.")?;
            drop(stdin);
            if child
                .wait()
                .await
                .map_err(|_| "Mail delivery failed.")?
                .success()
            {
                Ok(())
            } else {
                Err("Mail delivery failed.")
            }
        })
        .await
        .map_err(|_| "Mail delivery timed out.")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_header_injection_and_encodes_body() {
        let service = Sendmail {
            path: "/unused".into(),
            from: "forms@example.com".into(),
        };
        let mut message = Message {
            recipient: "owner@example.com".into(),
            sender_name: "Ord".into(),
            reply_to: None,
            subject: "Contact".into(),
            body: "Hello\nBcc: nobody@example.com".into(),
        };
        assert!(
            service
                .encode(&message)
                .unwrap()
                .contains("Content-Transfer-Encoding: base64")
        );
        message.subject = "Hello\r\nBcc: victim@example.com".into();
        assert!(service.encode(&message).is_err());
        message.subject = "Contact".into();
        message.recipient = "-bad@example.com\nBcc: victim@example.com".into();
        assert!(service.encode(&message).is_err());
    }
}
