//! Every human-readable line: `nuci: <level>: <message>` on stderr; stdout is
//! reserved for the command's product. The remote script's stage banners use
//! the same prefix.

use std::fmt::Display;

pub(crate) fn info(message: impl Display) {
    eprintln!("nuci: info: {message}");
}

pub(crate) fn warn(message: impl Display) {
    eprintln!("nuci: warn: {message}");
}

pub(crate) fn error(message: impl Display) {
    eprintln!("nuci: error: {message}");
}
