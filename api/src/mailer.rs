//! Outgoing email over SMTP. Configured with SMTP_* variables; with no SMTP_HOST email is simply off.

use lettre::{
    message::Mailbox, transport::smtp::authentication::Credentials, AsyncSmtpTransport,
    AsyncTransport, Message, Tokio1Executor,
};

#[derive(Clone, Debug)]
pub struct MailConfig {
    host: String,
    port: u16,
    username: Option<String>,
    password: Option<String>,
    /// "starttls", "tls" or "none"
    security: String,
    from: String,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl MailConfig {
    pub fn from_env() -> Option<Self> {
        let host = env("SMTP_HOST")?;
        let security = env("SMTP_SECURITY")
            .unwrap_or_else(|| "starttls".into())
            .to_lowercase();
        assert!(
            ["starttls", "tls", "none"].contains(&security.as_str()),
            "SMTP_SECURITY must be starttls, tls or none"
        );
        let default_port = match security.as_str() {
            "tls" => 465,
            "none" => 25,
            _ => 587,
        };
        let cfg = Self {
            host,
            port: env("SMTP_PORT").map_or(default_port, |p| {
                p.parse().expect("SMTP_PORT must be a number")
            }),
            username: env("SMTP_USERNAME"),
            password: env("SMTP_PASSWORD"),
            security,
            from: env("SMTP_FROM").unwrap_or_else(|| "Penny Pilot <noreply@localhost>".into()),
        };
        cfg.from
            .parse::<Mailbox>()
            .expect("SMTP_FROM must look like: Name <address@example.com>");
        Some(cfg)
    }

    pub async fn send(&self, to: &str, subject: &str, body: String) -> Result<(), String> {
        let msg = Message::builder()
            .from(self.from.parse::<Mailbox>().map_err(|e| e.to_string())?)
            .to(to.parse::<Mailbox>().map_err(|e| e.to_string())?)
            .subject(subject)
            .body(body)
            .map_err(|e| e.to_string())?;
        let builder = match self.security.as_str() {
            "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&self.host),
            "none" => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
                &self.host,
            )),
            _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.host),
        }
        .map_err(|e| e.to_string())?;
        let mut builder = builder
            .port(self.port)
            .timeout(Some(std::time::Duration::from_secs(15)));
        if let (Some(u), Some(p)) = (&self.username, &self.password) {
            builder = builder.credentials(Credentials::new(u.clone(), p.clone()));
        }
        builder
            .build()
            .send(msg)
            .await
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    }
}
