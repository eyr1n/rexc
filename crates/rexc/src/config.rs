//! The config file, `$XDG_CONFIG_HOME/rexc/config` (`~/.config/rexc/config`):
//! `key = value` lines as in Ghostty, `#` comments. It is the only place the
//! host is set.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rex_proto::Endpoint;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// An SSH destination (host alias, user@host, ssh://...) or unix:///path.
    pub host: Option<String>,
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => {
                let home = std::env::var_os("HOME").filter(|v| !v.is_empty()).ok_or_else(|| anyhow!("HOME is not set"))?;
                PathBuf::from(home).join(".config")
            }
        };
        Ok(base.join("rexc").join("config"))
    }

    pub fn load() -> Result<(Self, PathBuf)> {
        let path = Self::path()?;
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let config = Self::parse(&text).with_context(|| format!("in {}", path.display()))?;
        Ok((config, path))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut config = Self::default();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let n = i + 1;
            let (key, value) = line.split_once('=').ok_or_else(|| anyhow!("line {n}: expected `key = value`"))?;
            let key = key.trim();
            let value = unquote(value.trim());
            // An empty value goes back to the default, as in Ghostty.
            let value = (!value.is_empty()).then(|| value.to_owned());
            match key {
                "host" => config.host = value,
                _ => bail!("line {n}: unknown key `{key}` (the only key is `host`)"),
            }
        }
        Ok(config)
    }

    /// Where to connect, or an error saying what to write and where.
    pub fn endpoint(&self, path: &Path) -> Result<Endpoint> {
        let host = self
            .host
            .as_deref()
            .ok_or_else(|| anyhow!("no host: write `host = HOST` in {} (HOST as for ssh)", path.display()))?;
        Endpoint::parse(host).with_context(|| format!("host in {}", path.display()))
    }
}

fn unquote(v: &str) -> &str {
    v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_and_quotes() {
        let c = Config::parse("# where\n\nhost = build-box\n").unwrap();
        assert_eq!(c.host.as_deref(), Some("build-box"));
        let c = Config::parse("host=\"ssh://alice@box:2222\"").unwrap();
        assert_eq!(c.host.as_deref(), Some("ssh://alice@box:2222"));
    }

    #[test]
    fn later_lines_win_and_empty_resets() {
        assert_eq!(Config::parse("host = a\nhost = b\n").unwrap().host.as_deref(), Some("b"));
        assert_eq!(Config::parse("host = a\nhost =\n").unwrap().host, None);
    }

    #[test]
    fn rejects_unknown_keys_and_bad_lines() {
        let e = Config::parse("host = a\nfont = Mono 12\n").unwrap_err().to_string();
        assert!(e.contains("line 2") && e.contains("font"), "{e}");
        let e = Config::parse("host a\n").unwrap_err().to_string();
        assert!(e.contains("line 1"), "{e}");
    }

    #[test]
    fn endpoint_needs_a_host() {
        let path = Path::new("/c/rexc/config");
        let e = Config::default().endpoint(path).unwrap_err().to_string();
        assert!(e.contains("host = HOST") && e.contains("/c/rexc/config"), "{e}");
        let c = Config { host: Some("box".into()) };
        assert_eq!(c.endpoint(path).unwrap(), Endpoint::Ssh { destination: "box".into() });
    }
}
