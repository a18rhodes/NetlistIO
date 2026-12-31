// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Failures that abort a read, and how they surface in Python.

use pyo3::exceptions::{PyOSError, PyOverflowError, PyRuntimeError};
use pyo3::PyErr;
use std::io;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, ReadError>;

#[derive(Debug)]
pub enum ReadError {
    /// A file could not be read.
    Io { path: PathBuf, source: io::Error },
    /// The netlist exceeds a limit of the store.
    TooLarge(String),
    /// Python asked to stop, for example on Ctrl-C.
    Interrupted(PyErr),
    /// The parser threads could not be started.
    Threads(rayon::ThreadPoolBuildError),
}

/// Attaches the offending path to an I/O error.
pub trait AtPath<T> {
    fn at(self, path: &Path) -> Result<T>;
}

impl<T> AtPath<T> for io::Result<T> {
    fn at(self, path: &Path) -> Result<T> {
        self.map_err(|source| ReadError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

impl From<rayon::ThreadPoolBuildError> for ReadError {
    fn from(source: rayon::ThreadPoolBuildError) -> Self {
        ReadError::Threads(source)
    }
}

/// ``OSError(errno, message, filename)`` lets Python pick the subclass, such as
/// ``FileNotFoundError``, and fill in ``errno`` and ``filename``.
fn os_error(path: PathBuf, source: io::Error) -> PyErr {
    let text = source.to_string();
    match source.raw_os_error() {
        Some(code) => {
            let message = text.split(" (os error").next().unwrap_or_default().to_string();
            PyOSError::new_err((code, message, path))
        }
        None => PyOSError::new_err(format!("{}: {text}", path.display())),
    }
}

impl From<ReadError> for PyErr {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Io { path, source } => os_error(path, source),
            ReadError::TooLarge(message) => PyOverflowError::new_err(message),
            ReadError::Interrupted(error) => error,
            ReadError::Threads(source) => PyRuntimeError::new_err(source.to_string()),
        }
    }
}
