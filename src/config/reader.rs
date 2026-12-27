use std::collections::BTreeMap;
use std::sync::LazyLock;

use super::{ConfigError, ConfigProblem, FIELDS, Source};
use crate::gotext::{atoi, go_quote, trim};
use crate::secret::Secret;

static DEFAULTS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    FIELDS
        .iter()
        .filter_map(|field| {
            let default = field.default.as_ref()?.as_str()?;
            Some((field.env.clone()?, default.to_owned()))
        })
        .collect()
});

pub(crate) struct Reader<'a> {
    source: &'a Source,
    problems: Vec<ConfigProblem>,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(source: &'a Source) -> Reader<'a> {
        Reader {
            source,
            problems: Vec::new(),
        }
    }

    pub(crate) fn problem(&mut self, path: &str, text: String) {
        self.problems.push(ConfigProblem {
            path: path.to_owned(),
            text,
        });
    }

    pub(crate) fn finish<T>(self, value: T) -> Result<T, ConfigError> {
        if self.problems.is_empty() {
            return Ok(value);
        }
        Err(ConfigError {
            problems: self.problems,
        })
    }

    fn lookup(&self, name: &str) -> Option<String> {
        (self.source.lookup)(name)
    }

    pub(crate) fn text(&self, name: &str) -> String {
        let value = self
            .lookup(name)
            .map(|value| trim(&value).to_owned())
            .unwrap_or_default();
        if !value.is_empty() {
            return value;
        }
        DEFAULTS.get(name).cloned().unwrap_or_default()
    }

    pub(crate) fn required(&mut self, name: &str, hint: &str) -> String {
        let value = self.text(name);
        if value.is_empty() {
            self.problem(
                &name.to_ascii_lowercase(),
                format!("{name} is required{hint}"),
            );
        }
        value
    }

    pub(crate) fn secret(&self, name: &str) -> Secret {
        let value = Secret::new(self.lookup(name).unwrap_or_default());
        if trim(value.reveal()).is_empty() {
            return Secret::default();
        }
        value
    }

    /// With a problem it gives the declared default, which `retention_days` still reads.
    pub(crate) fn integer(&mut self, name: &str, low: i64, high: i64) -> i64 {
        let value = self.text(name);
        if let Some(number) = atoi(&value).filter(|number| (low..=high).contains(number)) {
            return number;
        }
        self.problem(
            &name.to_ascii_lowercase(),
            format!(
                "{name}: use a whole number from {low} to {high} (got {})",
                go_quote(&value)
            ),
        );
        DEFAULTS
            .get(name)
            .and_then(|default| atoi(default))
            .unwrap_or_default()
    }
}
