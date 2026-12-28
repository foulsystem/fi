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
use serde::{Deserialize, de::DeserializeOwned};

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
    #[error("a limit is at least {LEAST_TOKENS} tokens, not {0}")]
    FewTokens(u64),
}

/// The smallest limit of `[compaction]`.
const LEAST_TOKENS: u64 = 20_000;

/// The settings.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) model: String,
    pub(crate) effort: Effort,
    pub(crate) max_turns: NonZeroU32,
    pub(crate) trust: Vec<Trusted>,
    pub(crate) compaction: Compaction,
    pub(crate) store: Store,
    pub(crate) read: Read,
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

/// `[compaction]`.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Compaction {
    pub(crate) limit: Tokens,
    pub(crate) idle_limit: Tokens,
}

/// The size of a context above which it is compacted.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(try_from = "u64")]
pub(crate) struct Tokens(pub(crate) u64);

impl TryFrom<u64> for Tokens {
    type Error = ConfigError;

    fn try_from(tokens: u64) -> Result<Self, ConfigError> {
        if tokens < LEAST_TOKENS {
            Err(ConfigError::FewTokens(tokens))
        } else {
            Ok(Self(tokens))
        }
    }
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

/// `[read]`.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Read {
    /// Whether `read` leaves out the lines the model has already seen.
    pub(crate) skip_shown: bool,
}

/// `extensions/<name>.toml` of an extension that fi ships.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Extension {
    pub(crate) enabled: bool,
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
            effort: Effort::Medium,
            max_turns: NonZeroU32::MIN.saturating_add(199),
            trust: Vec::new(),
            compaction: Compaction::default(),
            store: Store::default(),
            read: Read::default(),
            anthropic: Anthropic::default(),
            log: Log::default(),
        }
    }
}

impl Default for Compaction {
    fn default() -> Self {
        Self {
            limit: Tokens(200_000),
            idle_limit: Tokens(100_000),
        }
    }
}

impl Default for Read {
    fn default() -> Self {
        Self { skip_shown: true }
    }
}

impl Default for Extension {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// The settings of the file at `path`, or the defaults when there is none.
pub(crate) fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source: Box::new(source),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(source) => Err(ConfigError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::{env, error::Error as _, fs, process};

    use fi::log::Level;
    use fi_anthropic::CacheLifetime;
    use fi_core::Effort;
    use fi_store::Format;

    use serde::de::DeserializeOwned;

    use super::{
        Anthropic, Compaction, Config, ConfigError, Extension, Log, Read, Store, Tokens, Trusted,
    };

    /// Reads a `config.toml` that holds `text`, or none at all.
    fn read<T: DeserializeOwned + Default>(
        name: &str,
        text: Option<&str>,
    ) -> Result<T, ConfigError> {
        let directory = std::env::temp_dir().join(format!("fi-config-{}-{name}", process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.toml");
        if let Some(text) = text {
            fs::write(&path, text).unwrap();
        }
        let config = super::read(&path);
        fs::remove_dir_all(&directory).unwrap();
        config
    }

    #[test]
    fn no_file_and_an_empty_one_give_the_defaults() {
        let defaults = Config {
            model: fi_anthropic::DEFAULT_MODEL.to_owned(),
            effort: Effort::Medium,
            max_turns: 200.try_into().unwrap(),
            trust: Vec::new(),
            compaction: Compaction {
                limit: Tokens(200_000),
                idle_limit: Tokens(100_000),
            },
            store: Store {
                format: Format::Sqlite,
            },
            read: Read { skip_shown: true },
            anthropic: Anthropic {
                cache: CacheLifetime::OneHour,
            },
            log: Log { level: Level::Info },
        };
        assert_eq!(read::<Config>("none", None).unwrap(), defaults);
        assert_eq!(read::<Config>("empty", Some("")).unwrap(), defaults);
    }

    #[test]
    fn every_key_is_read() {
        let text = r#"
            model = "m"
            effort = "low"
            max_turns = 1
            trust = ["/a/b", "~/src/c"]
            [compaction]
            limit = 20000
            idle_limit = 30000
            [store]
            format = "jsonl"
            [read]
            skip_shown = false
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
                Trusted(env::home_dir().unwrap().join("src/c")),
            ],
            compaction: Compaction {
                limit: Tokens(20_000),
                idle_limit: Tokens(30_000),
            },
            store: Store {
                format: Format::Jsonl,
            },
            read: Read { skip_shown: false },
            anthropic: Anthropic {
                cache: CacheLifetime::FiveMinutes,
            },
            log: Log {
                level: Level::Trace,
            },
        };
        assert_eq!(read::<Config>("full", Some(text)).unwrap(), expected);
    }

    #[test]
    fn an_extension_is_on_unless_its_file_says_otherwise() {
        let enabled = |name, text| read::<Extension>(name, text).map(|read| read.enabled);
        assert!(enabled("on", None).unwrap());
        assert!(!enabled("off", Some("enabled = false")).unwrap());
        enabled("typo", Some("enable = false")).unwrap_err();
    }

    #[test]
    fn an_error_names_what_is_wrong_and_the_file() {
        for (text, named) in [
            (r#"modle = "m""#, "modle"),
            ("[store]\nfromat = \"jsonl\"", "fromat"),
            ("[wbe]", "wbe"),
            (r#"effort = "hihg""#, "hihg"),
            ("max_turns = 0", "max_turns = 0"),
            ("[compaction]\nlimit = 19999", "limit = 19999"),
            ("[compaction]\nidle_limit = 19999", "idle_limit = 19999"),
            ("[compaction]\nmethod = \"vcc\"", "method"),
            ("max_turns = -1", "max_turns = -1"),
            (r#"trust = ["src/a"]"#, "`src/a`"),
            (r#"trust = ["~"]"#, "`~`"),
            (r#"trust = ["~other/a"]"#, "`~other/a`"),
        ] {
            let error = read::<Config>("wrong", Some(text)).unwrap_err();
            let outer = error.to_string();
            assert!(outer.ends_with("config.toml"), "{outer}");
            let cause = error.source().unwrap().to_string();
            assert!(cause.contains(named), "{cause}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error() {
        let error = super::read::<Config>(&std::env::temp_dir()).unwrap_err();
        assert!(matches!(error, ConfigError::Read { .. }), "{error:?}");
    }
}
