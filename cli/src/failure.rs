// SPDX-License-Identifier: GPL-3.0-or-later

//! User-facing errors and suggested next steps.

use std::fmt;
use std::path::Path;

use flash_core::files::FileError;
use flash_core::settings::SettingsError;
use flash_core::{Cause, Error};

#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub help: Vec<String>,
    /// Set when the user declined to continue, meaning the message is not an error.
    pub canceled: bool,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            help: Vec::new(),
            canceled: false,
        }
    }

    pub fn canceled() -> Self {
        Self {
            canceled: true,
            ..Self::new("Canceled")
        }
    }

    pub fn file(path: &Path, error: &dyn fmt::Display) -> Self {
        Self::new(format!("{}: {error}", path.display()))
    }

    /// Describes a failure to copy settings into the firmware. `option` is the command-line
    /// option that requested it.
    pub fn settings(path: &Path, error: &SettingsError, option: &str) -> Self {
        let mut failure = Self::file(path, error);
        if *error == SettingsError::Incompatible {
            failure.help.push(format!(
                "Nothing was written to the keyboard. To flash anyway without these settings, run \
                 the command again without {option}."
            ));
        }
        failure
    }

    /// Describes a failed flash. `retry` is the command to try again.
    pub fn flash(error: &Error, retry: &str) -> Self {
        Self {
            help: error.help(&format!("run:\n  {retry}")),
            ..Self::new(error.to_string())
        }
    }
}

impl From<Cause> for Failure {
    fn from(cause: Cause) -> Self {
        Self {
            help: cause.help().map(str::to_owned).into_iter().collect(),
            ..Self::new(cause.to_string())
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        error.cause.into()
    }
}

impl From<FileError> for Failure {
    fn from(error: FileError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<SettingsError> for Failure {
    fn from(error: SettingsError) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.canceled {
            write!(f, "{}", self.message)?;
        } else {
            write!(f, "Error: {}", self.message)?;
        }
        for help in &self.help {
            write!(f, "\n{help}")?;
        }
        Ok(())
    }
}
