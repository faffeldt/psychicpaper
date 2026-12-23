use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use jiff::tz::TimeZone;

pub struct Config {
    pub listen: SocketAddr,
    pub db: PathBuf,
    pub interval: Duration,
    pub timezone: TimeZone,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let var = |name| var(name).filter(|value| !value.is_empty());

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
        })
    }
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
    }
}
