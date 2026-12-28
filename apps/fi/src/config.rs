//! `config.toml`: every key has a default, and a key that does nothing is an error.

use std::{
    env, fs, io,
    num::NonZeroU32,
    path::{Path, PathBuf},
};

use fi::log::Level;
use fi_anthropic::{CacheLifetime, DEFAULT_MODEL};
use fi_core::Effort;
use fi_store::Format;
use serde::Deserialize;

/// Why the settings could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ConfigError {
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot parse {}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("`{0}` is neither absolute nor starts with ~/")]
    Relative(String),
    #[error("cannot find the home directory for `{0}`")]
    NoHome(String),
}

/// The settings.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) model: String,
    pub(crate) effort: Effort,
    pub(crate) max_turns: NonZeroU32,
    pub(crate) trust: Vec<Trusted>,
    pub(crate) store: Store,
    pub(crate) nu: Nu,
    pub(crate) anthropic: Anthropic,
    pub(crate) log: Log,
}

/// An entry of `trust`, with its leading `~/` replaced.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Trusted(pub(crate) PathBuf);

impl TryFrom<String> for Trusted {
    type Error = ConfigError;

    fn try_from(entry: String) -> Result<Self, ConfigError> {
        let path = Path::new(&entry);
        match path.strip_prefix("~") {
            Ok(below) if entry.starts_with("~/") => match home() {
                Some(home) => Ok(Self(home.join(below))),
                None => Err(ConfigError::NoHome(entry)),
            },
            _ if path.is_absolute() => Ok(Self(path.to_owned())),
            _ => Err(ConfigError::Relative(entry)),
        }
    }
}

/// The home directory, when it is an absolute path.
pub(crate) fn home() -> Option<PathBuf> {
    env::home_dir().filter(|home| home.is_absolute())
}

/// `[store]`.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Store {
    #[serde(with = "FormatName")]
    pub(crate) format: Format,
}

/// The names [`Format`] has in the file.
#[derive(Deserialize)]
#[serde(remote = "Format", rename_all = "lowercase")]
enum FormatName {
    Sqlite,
    Jsonl,
}

/// `[nu]`.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Nu {
    pub(crate) rtk: bool,
}

/// `[log]`.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Log {
    pub(crate) level: Level,
}

/// `[anthropic]`.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Anthropic {
    pub(crate) cache: CacheLifetime,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL.to_owned(),
            effort: Effort::High,
            max_turns: NonZeroU32::MIN.saturating_add(199),
            trust: Vec::new(),
            store: Store::default(),
            nu: Nu::default(),
            anthropic: Anthropic::default(),
            log: Log::default(),
        }
    }
}

impl Default for Nu {
    fn default() -> Self {
        Self { rtk: true }
    }
}

impl Config {
    /// The settings of the file at `path`, or the defaults when there is none.
    pub(crate) fn read(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|source| ConfigError::Parse {
                path: path.to_owned(),
                source: Box::new(source),
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, fs, process};

    use fi::log::Level;
    use fi_anthropic::CacheLifetime;
    use fi_core::Effort;
    use fi_store::Format;

    use super::{Anthropic, Config, ConfigError, Log, Nu, Store, Trusted, home};

    /// Reads a `config.toml` that holds `text`, or none at all.
    fn read(name: &str, text: Option<&str>) -> Result<Config, ConfigError> {
        let directory = std::env::temp_dir().join(format!("fi-config-{}-{name}", process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.toml");
        if let Some(text) = text {
            fs::write(&path, text).unwrap();
        }
        let config = Config::read(&path);
        fs::remove_dir_all(&directory).unwrap();
        config
    }

    #[test]
    fn no_file_and_an_empty_one_give_the_defaults() {
        let defaults = Config {
            model: fi_anthropic::DEFAULT_MODEL.to_owned(),
            effort: Effort::High,
            max_turns: 200.try_into().unwrap(),
            trust: Vec::new(),
            store: Store {
                format: Format::Sqlite,
            },
            nu: Nu { rtk: true },
            anthropic: Anthropic {
                cache: CacheLifetime::OneHour,
            },
            log: Log { level: Level::Info },
        };
        assert_eq!(read("none", None).unwrap(), defaults);
        assert_eq!(read("empty", Some("")).unwrap(), defaults);
    }

    #[test]
    fn every_key_is_read() {
        let text = r#"
            model = "m"
            effort = "low"
            max_turns = 1
            trust = ["/a/b", "~/src/c"]
            [store]
            format = "jsonl"
            [nu]
            rtk = false
            [anthropic]
            cache = "5m"
            [log]
            level = "trace"
        "#;
        let expected = Config {
            model: "m".to_owned(),
            effort: Effort::Low,
            max_turns: 1.try_into().unwrap(),
            trust: vec![
                Trusted("/a/b".into()),
                Trusted(home().unwrap().join("src/c")),
            ],
            store: Store {
                format: Format::Jsonl,
            },
            nu: Nu { rtk: false },
            anthropic: Anthropic {
                cache: CacheLifetime::FiveMinutes,
            },
            log: Log {
                level: Level::Trace,
            },
        };
        assert_eq!(read("full", Some(text)).unwrap(), expected);
    }

    #[test]
    fn an_error_names_what_is_wrong_and_the_file() {
        for (text, named) in [
            (r#"modle = "m""#, "modle"),
            ("[store]\nfromat = \"jsonl\"", "fromat"),
            ("[wbe]", "wbe"),
            (r#"effort = "hihg""#, "hihg"),
            ("max_turns = 0", "max_turns = 0"),
            ("max_turns = -1", "max_turns = -1"),
            (r#"trust = ["src/a"]"#, "`src/a`"),
            (r#"trust = ["~"]"#, "`~`"),
            (r#"trust = ["~other/a"]"#, "`~other/a`"),
        ] {
            let error = read("wrong", Some(text)).unwrap_err();
            let outer = error.to_string();
            assert!(outer.ends_with("config.toml"), "{outer}");
            let cause = error.source().unwrap().to_string();
            assert!(cause.contains(named), "{cause}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error() {
        let error = Config::read(&std::env::temp_dir()).unwrap_err();
        assert!(matches!(error, ConfigError::Read { .. }), "{error:?}");
    }
}
