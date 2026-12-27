use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use jiff::tz::TimeZone;
use url::Url;

pub struct Config {
    pub listen: SocketAddr,
    pub db: PathBuf,
    pub interval: Duration,
    pub timezone: TimeZone,
    /// `None` when no model is chosen, everything but ranking and the agent works without one.
    pub ai: Option<AiConfig>,
}

pub struct AiConfig {
    pub url: String,
    pub key: Key,
    pub ranking_model: Option<String>,
    pub chat_model: Option<String>,
}

#[derive(Clone)]
pub enum Key {
    None,
    /// Signed in on the login page.
    ChatGpt,
    Value(String),
    /// Prints the key. Meant for logins that expire, where another program keeps them fresh.
    Command(String),
}

const DEFAULT_AI_URL: &str = "https://api.openai.com/v1";

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());

        let listen = var("PSYCHICPAPER_LISTEN").unwrap_or_else(|| "127.0.0.1:8080".into());
        let minutes = var("PSYCHICPAPER_INTERVAL_MINUTES").unwrap_or_else(|| "120".into());
        let minutes: u32 = minutes
            .parse()
            .context("PSYCHICPAPER_INTERVAL_MINUTES must be a whole number")?;
        ensure!(minutes > 0, "PSYCHICPAPER_INTERVAL_MINUTES must be at least 1");

        Ok(Self {
            listen: listen
                .parse()
                .context("PSYCHICPAPER_LISTEN must look like 127.0.0.1:8080")?,
            db: var("PSYCHICPAPER_DB")
                .unwrap_or_else(|| "psychicpaper.db".into())
                .into(),
            interval: Duration::from_secs(u64::from(minutes) * 60),
            timezone: match var("TZ") {
                Some(name) => TimeZone::try_system_with_tz_env(Some(name.as_bytes()))
                    .context("TZ must be a time zone such as Europe/Berlin")?,
                None => TimeZone::system(),
            },
            ai: ai(var)?,
        })
    }
}

fn ai(var: impl Fn(&str) -> Option<String>) -> Result<Option<AiConfig>> {
    let ranking_model = var("PSYCHICPAPER_AI_RANKING_MODEL");
    let chat_model = var("PSYCHICPAPER_AI_CHAT_MODEL");
    if ranking_model.is_none() && chat_model.is_none() {
        return Ok(None);
    }
    let url = var("PSYCHICPAPER_AI_URL").unwrap_or_else(|| DEFAULT_AI_URL.into());
    let is_web_address = Url::parse(&url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    ensure!(is_web_address, "PSYCHICPAPER_AI_URL must look like {DEFAULT_AI_URL}");
    let key = match (var("PSYCHICPAPER_AI_KEY"), var("PSYCHICPAPER_AI_KEY_COMMAND")) {
        (Some(_), Some(_)) => bail!("set either PSYCHICPAPER_AI_KEY or PSYCHICPAPER_AI_KEY_COMMAND, not both"),
        (Some(key), None) => Key::Value(key),
        (None, Some(command)) => Key::Command(command),
        // A model on the own computer usually needs no key.
        (None, None) if url != DEFAULT_AI_URL => Key::None,
        (None, None) => Key::ChatGpt,
    };
    Ok(Some(AiConfig {
        url,
        key,
        ranking_model,
        chat_model,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> Result<Config> {
        Config::from_vars(|name| {
            let (_, value) = vars.iter().find(|(key, _)| *key == name)?;
            Some(value.to_string())
        })
    }

    #[test]
    fn defaults_listen_on_localhost_only() {
        let config = config(&[]).unwrap();
        assert!(config.listen.ip().is_loopback());
        assert_eq!(config.interval, Duration::from_secs(2 * 60 * 60));
        assert!(config.ai.is_none());
    }

    #[test]
    fn each_ai_action_is_switched_on_by_choosing_its_model() {
        let ai = config(&[
            ("PSYCHICPAPER_AI_CHAT_MODEL", "large"),
            ("PSYCHICPAPER_AI_KEY_COMMAND", "print-key"),
        ])
        .unwrap()
        .ai
        .unwrap();
        assert_eq!((ai.ranking_model, ai.chat_model.as_deref()), (None, Some("large")));
        assert_eq!(ai.url, "https://api.openai.com/v1");
        assert!(matches!(ai.key, Key::Command(command) if command == "print-key"));

        let ai = config(&[
            ("PSYCHICPAPER_AI_RANKING_MODEL", "small"),
            ("PSYCHICPAPER_AI_URL", "http://localhost:11434/v1"),
        ])
        .unwrap()
        .ai
        .unwrap();
        assert_eq!((ai.ranking_model.as_deref(), ai.chat_model), (Some("small"), None));
        assert_eq!(ai.url, "http://localhost:11434/v1");
        assert!(matches!(ai.key, Key::None));
    }

    #[test]
    fn openai_without_a_key_uses_the_chatgpt_login() {
        let ai = config(&[("PSYCHICPAPER_AI_RANKING_MODEL", "small")])
            .unwrap()
            .ai
            .unwrap();
        assert!(matches!(ai.key, Key::ChatGpt));
    }

    #[test]
    fn every_setting_is_used() {
        let config = config(&[
            ("PSYCHICPAPER_LISTEN", "0.0.0.0:9000"),
            ("PSYCHICPAPER_DB", "/data/news.db"),
            ("PSYCHICPAPER_INTERVAL_MINUTES", "30"),
            ("TZ", ":Europe/Berlin"),
        ])
        .unwrap();
        assert_eq!(config.listen, "0.0.0.0:9000".parse().unwrap());
        assert_eq!(config.db, PathBuf::from("/data/news.db"));
        assert_eq!(config.interval, Duration::from_secs(30 * 60));
        assert_eq!(config.timezone.iana_name(), Some("Europe/Berlin"));
    }

    #[test]
    fn invalid_settings_stop_the_start() {
        for (name, value) in [
            ("PSYCHICPAPER_LISTEN", "8080"),
            ("PSYCHICPAPER_INTERVAL_MINUTES", "0"),
            ("PSYCHICPAPER_INTERVAL_MINUTES", "2h"),
            ("TZ", "Mars/Olympus"),
        ] {
            assert!(config(&[(name, value)]).is_err(), "{name}={value}");
        }
        let model = ("PSYCHICPAPER_AI_RANKING_MODEL", "small");
        let key = ("PSYCHICPAPER_AI_KEY", "secret");
        assert!(config(&[model, key]).is_ok());
        assert!(config(&[model, key, ("PSYCHICPAPER_AI_KEY_COMMAND", "print-key")]).is_err());
        assert!(config(&[model, key, ("PSYCHICPAPER_AI_URL", "localhost")]).is_err());
    }
}
