//! Shared, opt-in mail transports. The local sendmail transport is configured
//! server-only; the Mail plugin configures workspace SMTP and Resend transports.
//! SMTP connections are DNS-pinned to public addresses on standard submission
//! ports, and credentials are never sent over plaintext connections.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::{future::Future, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
};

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

fn valid_message(message: &Message) -> Result<(), &'static str> {
    if !valid_address(&message.recipient)
        || !valid_header(&message.subject)
        || !valid_header(&message.sender_name)
        || message.reply_to.as_ref().is_some_and(|v| !valid_address(v))
        || message.body.len() > 200_000
    {
        return Err("Invalid email message.");
    }
    Ok(())
}

fn encode(message: &Message, from: &str) -> Result<String, &'static str> {
    valid_message(message)?;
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
    let date = httpdate::fmt_http_date(std::time::SystemTime::now());
    let domain = from.rsplit('@').next().unwrap_or("localhost");
    let message_id = format!("{:032x}@{domain}", rand::random::<u128>());
    Ok(format!(
        "Date: {date}\r\nFrom: {} <{}>\r\nTo: {}\r\n{reply}Message-ID: <{message_id}>\r\nSubject: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{body}\r\n",
        encoded(&message.sender_name),
        from,
        message.recipient,
        encoded(&message.subject)
    ))
}

/// The resolved mail transport for a workspace.
pub enum Transport {
    Sendmail(Sendmail),
    Smtp(Smtp),
    Resend(Resend),
}

impl Transport {
    pub fn describe(&self) -> String {
        match self {
            Self::Sendmail(_) => "local sendmail".to_owned(),
            Self::Smtp(smtp) => format!("SMTP ({}:{})", smtp.host, smtp.port),
            Self::Resend(_) => "Resend".to_owned(),
        }
    }
}

impl MailService for Transport {
    async fn send(&self, message: &Message) -> Result<(), &'static str> {
        match self {
            Self::Sendmail(service) => service.send(message).await,
            Self::Smtp(service) => service.send(message).await,
            Self::Resend(service) => service.send(message).await,
        }
    }
}

impl Sendmail {
    pub fn configured() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("ORD_SENDMAIL_PATH")?);
        let from = std::env::var("ORD_MAIL_FROM").ok()?;
        (path.is_absolute() && path.is_file() && valid_address(&from))
            .then_some(Self { path, from })
    }
}

impl MailService for Sendmail {
    async fn send(&self, message: &Message) -> Result<(), &'static str> {
        let bytes = encode(message, &self.from)?;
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

// ---------- SMTP ----------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SmtpSecurity {
    Tls,
    StartTls,
    Plain,
}

pub const SMTP_PORTS: [u16; 4] = [25, 465, 587, 2525];
const SMTP_LINE: usize = 8 * 1024;
const SMTP_LINES: usize = 100;

pub struct Smtp {
    host: String,
    port: u16,
    security: SmtpSecurity,
    username: String,
    password: String,
    from: String,
}

pub fn valid_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

impl Smtp {
    pub fn new(
        host: &str,
        port: u16,
        security: SmtpSecurity,
        username: &str,
        password: &str,
        from: &str,
    ) -> Option<Self> {
        if !valid_host(host)
            || !SMTP_PORTS.contains(&port)
            || !valid_address(from)
            || username.len() > 320
            || !username.chars().all(|c| c.is_ascii_graphic() || c == ' ')
            || password.len() > 512
            || !password.bytes().all(|b| b.is_ascii_graphic())
            || (security == SmtpSecurity::Plain && !password.is_empty())
        {
            return None;
        }
        Some(Self {
            host: host.to_owned(),
            port,
            security,
            username: username.to_owned(),
            password: password.to_owned(),
            from: from.to_owned(),
        })
    }

    fn connector(
        &self,
    ) -> Result<
        (
            tokio_rustls::TlsConnector,
            tokio_rustls::rustls::pki_types::ServerName<'static>,
        ),
        &'static str,
    > {
        let mut roots = tokio_rustls::rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
        let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| "TLS configuration failed.")?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from(self.host.clone())
            .map_err(|_| "Invalid SMTP host name.")?;
        Ok((tokio_rustls::TlsConnector::from(Arc::new(config)), name))
    }

    async fn connect(&self) -> Result<TcpStream, &'static str> {
        let addresses = tokio::net::lookup_host((self.host.as_str(), self.port))
            .await
            .map_err(|_| "The SMTP host could not be resolved.")?
            .collect::<Vec<_>>();
        if addresses.is_empty() || addresses.iter().any(|a| !public_ip(a.ip())) {
            return Err("The SMTP host must resolve to public addresses only.");
        }
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect(addresses.as_slice()),
        )
        .await
        .map_err(|_| "Connecting to the SMTP server timed out.")?
        .map_err(|_| "Could not connect to the SMTP server.")?;
        stream.set_nodelay(true).ok();
        Ok(stream)
    }

    async fn deliver(&self, message: &Message, data: &str) -> Result<(), &'static str> {
        let ehlo = self.from.rsplit('@').next().unwrap_or("localhost");
        let ehlo = format!("EHLO {ehlo}\r\n");
        let mut tcp = self.connect().await?;
        match self.security {
            SmtpSecurity::Tls => {
                let (connector, name) = self.connector()?;
                let tls =
                    tokio::time::timeout(Duration::from_secs(10), connector.connect(name, tcp))
                        .await
                        .map_err(|_| "The SMTP TLS handshake timed out.")?
                        .map_err(|_| "The SMTP TLS handshake failed.")?;
                let (read, mut write) = tokio::io::split(tls);
                let mut reader = BufReader::new(read);
                smtp_expect(&mut reader, &[220], "The SMTP server did not greet.").await?;
                let caps = smtp_command(
                    &mut reader,
                    &mut write,
                    ehlo.as_bytes(),
                    &[250],
                    "The SMTP server refused EHLO.",
                )
                .await?;
                self.deliver_session(&mut reader, &mut write, &caps, message, data)
                    .await
            }
            SmtpSecurity::StartTls => {
                {
                    let (read, mut write) = tcp.split();
                    let mut reader = BufReader::new(read);
                    smtp_expect(&mut reader, &[220], "The SMTP server did not greet.").await?;
                    smtp_command(
                        &mut reader,
                        &mut write,
                        ehlo.as_bytes(),
                        &[250],
                        "The SMTP server refused EHLO.",
                    )
                    .await?;
                    smtp_command(
                        &mut reader,
                        &mut write,
                        b"STARTTLS\r\n",
                        &[220],
                        "The SMTP server refused STARTTLS.",
                    )
                    .await?;
                }
                let (connector, name) = self.connector()?;
                let tls =
                    tokio::time::timeout(Duration::from_secs(10), connector.connect(name, tcp))
                        .await
                        .map_err(|_| "The SMTP TLS handshake timed out.")?
                        .map_err(|_| "The SMTP TLS handshake failed.")?;
                let (read, mut write) = tokio::io::split(tls);
                let mut reader = BufReader::new(read);
                let caps = smtp_command(
                    &mut reader,
                    &mut write,
                    ehlo.as_bytes(),
                    &[250],
                    "The SMTP server refused EHLO.",
                )
                .await?;
                self.deliver_session(&mut reader, &mut write, &caps, message, data)
                    .await
            }
            SmtpSecurity::Plain => {
                let (read, mut write) = tcp.split();
                let mut reader = BufReader::new(read);
                smtp_expect(&mut reader, &[220], "The SMTP server did not greet.").await?;
                let caps = smtp_command(
                    &mut reader,
                    &mut write,
                    ehlo.as_bytes(),
                    &[250],
                    "The SMTP server refused EHLO.",
                )
                .await?;
                self.deliver_session(&mut reader, &mut write, &caps, message, data)
                    .await
            }
        }
    }

    async fn deliver_session<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
        &self,
        reader: &mut BufReader<R>,
        writer: &mut W,
        capabilities: &[String],
        message: &Message,
        data: &str,
    ) -> Result<(), &'static str> {
        if !self.password.is_empty() {
            let methods = smtp_auth_methods(capabilities);
            let rejected = "The SMTP server rejected the configured credentials.";
            if methods.iter().any(|m| m.eq_ignore_ascii_case("PLAIN")) {
                let token = STANDARD.encode(format!("\0{}\0{}", self.username, self.password));
                smtp_command(
                    reader,
                    writer,
                    format!("AUTH PLAIN {token}\r\n").as_bytes(),
                    &[235],
                    rejected,
                )
                .await?;
            } else if methods.iter().any(|m| m.eq_ignore_ascii_case("LOGIN")) {
                smtp_command(reader, writer, b"AUTH LOGIN\r\n", &[334], rejected).await?;
                smtp_command(
                    reader,
                    writer,
                    format!("{}\r\n", STANDARD.encode(&self.username)).as_bytes(),
                    &[334],
                    rejected,
                )
                .await?;
                smtp_command(
                    reader,
                    writer,
                    format!("{}\r\n", STANDARD.encode(&self.password)).as_bytes(),
                    &[235],
                    rejected,
                )
                .await?;
            } else {
                return Err("The SMTP server does not offer AUTH PLAIN or LOGIN.");
            }
        }
        smtp_command(
            reader,
            writer,
            format!("MAIL FROM:<{}>\r\n", self.from).as_bytes(),
            &[250],
            "The SMTP server rejected the sender address.",
        )
        .await?;
        smtp_command(
            reader,
            writer,
            format!("RCPT TO:<{}>\r\n", message.recipient).as_bytes(),
            &[250, 251],
            "The SMTP server rejected the recipient.",
        )
        .await?;
        smtp_command(
            reader,
            writer,
            b"DATA\r\n",
            &[354],
            "The SMTP server refused the message data.",
        )
        .await?;
        smtp_command(
            reader,
            writer,
            format!("{}.\r\n", dot_stuffed(data)).as_bytes(),
            &[250],
            "The SMTP server refused the message body.",
        )
        .await?;
        let _ = smtp_command(reader, writer, b"QUIT\r\n", &[221], "").await;
        Ok(())
    }
}

fn smtp_auth_methods(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.get(4..).unwrap_or(""))
        .filter(|text| *text == "AUTH" || text.starts_with("AUTH ") || text.starts_with("AUTH="))
        .flat_map(|text| {
            text[4..]
                .trim_start_matches([' ', '='])
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn dot_stuffed(data: &str) -> String {
    data.split("\r\n")
        .map(|line| {
            if line.starts_with('.') {
                format!(".{line}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

async fn smtp_reply<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<(u16, Vec<String>), &'static str> {
    let mut lines = Vec::new();
    let code = loop {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut line))
            .await
            .map_err(|_| "The SMTP server timed out.")?
            .map_err(|_| "Could not read the SMTP response.")?;
        if read == 0 {
            return Err("The SMTP server closed the connection.");
        }
        if read > SMTP_LINE {
            return Err("The SMTP response line is too long.");
        }
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        let bytes = line.as_bytes();
        if bytes.len() < 3 || !bytes[..3].iter().all(u8::is_ascii_digit) {
            return Err("The SMTP server returned an unexpected response.");
        }
        let code = bytes[..3]
            .iter()
            .fold(0u16, |code, b| code * 10 + u16::from(b - b'0'));
        let separator = bytes.get(3).copied();
        lines.push(line);
        match separator {
            None | Some(b' ') => break code,
            Some(b'-') if lines.len() < SMTP_LINES => {}
            _ => return Err("The SMTP server returned an unexpected response."),
        }
    };
    Ok((code, lines))
}

async fn smtp_expect<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    accept: &[u16],
    error: &'static str,
) -> Result<Vec<String>, &'static str> {
    let (code, lines) = smtp_reply(reader).await?;
    if !accept.contains(&code) {
        return Err(error);
    }
    Ok(lines)
}

async fn smtp_command<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    command: &[u8],
    accept: &[u16],
    error: &'static str,
) -> Result<Vec<String>, &'static str> {
    tokio::time::timeout(Duration::from_secs(15), writer.write_all(command))
        .await
        .map_err(|_| "The SMTP server timed out.")?
        .map_err(|_| "Could not write to the SMTP server.")?;
    smtp_expect(reader, accept, error).await
}

impl MailService for Smtp {
    async fn send(&self, message: &Message) -> Result<(), &'static str> {
        let data = encode(message, &self.from)?;
        tokio::time::timeout(Duration::from_secs(60), self.deliver(message, &data))
            .await
            .map_err(|_| "Mail delivery timed out.")?
    }
}

// ---------- Resend ----------

pub struct Resend {
    key: String,
    from: String,
}

impl Resend {
    pub fn new(key: &str, from: &str) -> Option<Self> {
        (!key.is_empty()
            && key.len() <= 512
            && key.bytes().all(|b| b.is_ascii_graphic())
            && valid_address(from))
        .then(|| Self {
            key: key.to_owned(),
            from: from.to_owned(),
        })
    }
}

impl MailService for Resend {
    async fn send(&self, message: &Message) -> Result<(), &'static str> {
        valid_message(message)?;
        let name: String = message
            .sender_name
            .trim()
            .chars()
            .filter(|c| !matches!(c, '"' | '\\'))
            .collect();
        let from = if name.is_empty() {
            self.from.clone()
        } else {
            format!("{name} <{}>", self.from)
        };
        let mut body = json!({
            "from": from,
            "to": [message.recipient],
            "subject": message.subject,
            "text": message.body,
        });
        if let Some(reply) = &message.reply_to {
            body["reply_to"] = json!([reply]);
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "Mail transport unavailable.")?;
        let response = client
            .post("https://api.resend.com/emails")
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .map_err(|_| "Resend could not be reached or timed out.")?;
        match response.status().as_u16() {
            200..=299 => Ok(()),
            401 | 403 => Err("Resend rejected the API key."),
            422 => Err("Resend rejected the message; check the sender domain and key permissions."),
            429 => Err("Resend rate limit reached. Try again later."),
            _ => Err("Mail delivery failed."),
        }
    }
}

fn public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 168 || b == 0 || (b == 2 && c == 0)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        std::net::IpAddr::V6(ip) => {
            let segments = ip.segments();
            (segments[0] & 0xe000) == 0x2000
                && segments[0] != 0x2002
                && !(segments[0] == 0x2001 && (segments[1] < 0x200 || segments[1] == 0xdb8))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_header_injection_and_encodes_body() {
        let mut message = Message {
            recipient: "owner@example.com".into(),
            sender_name: "Ord".into(),
            reply_to: None,
            subject: "Contact".into(),
            body: "Hello\nBcc: nobody@example.com".into(),
        };
        assert!(
            encode(&message, "forms@example.com")
                .unwrap()
                .contains("Content-Transfer-Encoding: base64")
        );
        message.subject = "Hello\r\nBcc: victim@example.com".into();
        assert!(encode(&message, "forms@example.com").is_err());
        message.subject = "Contact".into();
        message.recipient = "-bad@example.com\nBcc: victim@example.com".into();
        assert!(encode(&message, "forms@example.com").is_err());
    }

    #[test]
    fn smtp_validation_limits_ports_and_requires_tls_for_auth() {
        assert!(
            Smtp::new(
                "smtp.example.com",
                587,
                SmtpSecurity::StartTls,
                "user",
                "secret",
                "forms@example.com"
            )
            .is_some()
        );
        for args in [
            ("bad host!", 587, SmtpSecurity::Tls),
            ("smtp.example.com", 22, SmtpSecurity::Tls),
            ("smtp.example.com", 25, SmtpSecurity::Plain),
        ] {
            assert!(
                Smtp::new(
                    args.0,
                    args.1,
                    args.2,
                    "user",
                    "secret",
                    "forms@example.com"
                )
                .is_none()
            );
        }
        assert!(
            Smtp::new(
                "relay.example.com",
                25,
                SmtpSecurity::Plain,
                "",
                "",
                "forms@example.com"
            )
            .is_some()
        );
    }

    #[test]
    fn smtp_parses_auth_capabilities_and_dot_stuffs() {
        let caps = vec![
            "250-mail.example.com".to_owned(),
            "250-AUTH PLAIN LOGIN".to_owned(),
            "250 AUTH=OAUTH".to_owned(),
            "250 SIZE 1000".to_owned(),
        ];
        let methods = smtp_auth_methods(&caps);
        assert!(methods.iter().any(|m| m == "PLAIN"));
        assert!(methods.iter().any(|m| m == "LOGIN"));
        assert!(methods.iter().any(|m| m == "OAUTH"));
        assert_eq!(dot_stuffed("line\r\n.dot\r\nlast"), "line\r\n..dot\r\nlast");
    }

    #[test]
    fn resend_requires_key_and_valid_from() {
        assert!(Resend::new("re_abc", "forms@example.com").is_some());
        assert!(Resend::new("", "forms@example.com").is_none());
        assert!(Resend::new("re_abc", "not-an-address").is_none());
        assert!(Resend::new("bad\nkey", "forms@example.com").is_none());
    }
}
