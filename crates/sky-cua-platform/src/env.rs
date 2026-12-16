//! Read access to environment variables as a value.
//!
//! Public entry points read [`Env::process`]. Everything below them takes an
//! `&Env`, so a test describes the environment it needs instead of mutating the
//! one every other thread in the process shares.

use std::{collections::BTreeMap, env::VarError, ffi::OsString, sync::Arc};

/// The process environment, optionally overlaid with fixed values.
#[derive(Clone, Debug)]
pub struct Env {
    inherit: bool,
    /// `None` hides an inherited variable.
    overrides: Arc<BTreeMap<String, Option<OsString>>>,
}

impl Env {
    /// The live process environment.
    #[must_use]
    pub fn process() -> Self {
        Self {
            inherit: true,
            overrides: Arc::default(),
        }
    }

    /// An environment with no variables set.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            inherit: false,
            overrides: Arc::default(),
        }
    }

    #[must_use]
    pub fn with(mut self, key: impl Into<String>, value: impl Into<OsString>) -> Self {
        Arc::make_mut(&mut self.overrides).insert(key.into(), Some(value.into()));
        self
    }

    #[must_use]
    pub fn without(mut self, key: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.overrides).insert(key.into(), None);
        self
    }

    /// Like [`std::env::var_os`].
    #[must_use]
    pub fn var_os(&self, key: &str) -> Option<OsString> {
        match self.overrides.get(key) {
            Some(value) => value.clone(),
            None if self.inherit => std::env::var_os(key),
            None => None,
        }
    }

    /// Like [`std::env::var`].
    pub fn var(&self, key: &str) -> Result<String, VarError> {
        self.var_os(key)
            .ok_or(VarError::NotPresent)?
            .into_string()
            .map_err(VarError::NotUnicode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_replace_and_hide_inherited_values() {
        let inherited = std::env::var_os("PATH").expect("PATH is set");
        let env = Env::process();
        assert_eq!(env.var_os("PATH"), Some(inherited.clone()));

        let replaced = env.clone().with("PATH", "/fixture");
        assert_eq!(replaced.var("PATH").as_deref(), Ok("/fixture"));
        assert_eq!(replaced.without("PATH").var_os("PATH"), None);
        assert_eq!(env.var_os("PATH"), Some(inherited));
        assert_eq!(Env::empty().var("PATH"), Err(VarError::NotPresent));
    }

    #[cfg(unix)]
    #[test]
    fn var_reports_invalid_unicode_like_the_standard_library() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(vec![0xff]);
        let env = Env::empty().with("KEY", raw.clone());
        assert_eq!(env.var("KEY"), Err(VarError::NotUnicode(raw)));
    }
}
