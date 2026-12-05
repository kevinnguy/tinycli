//! The confirm flow. One keypress, read from /dev/tty (falling back to
//! stdin when there is no tty): y accept, e edit, r regenerate, q cancel.
//! Nothing is committed, written, or sent without a keypress.

use anyhow::Result;
use std::io::{Read, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Accept,
    Edit,
    Regenerate,
    Cancel,
}

/// Show `label` and the proposed `output`, then wait for one keypress.
pub fn confirm(label: &str, output: &str) -> Result<Action> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(out)?;
    writeln!(out, "------------------------------------------------")?;
    writeln!(out, "{output}")?;
    writeln!(out, "------------------------------------------------")?;
    write!(out, "{label} [y/e/r/q] ")?;
    out.flush()?;

    let key = read_key()?;
    writeln!(out)?;
    Ok(match key {
        b'y' | b'Y' => Action::Accept,
        b'e' | b'E' => Action::Edit,
        b'r' | b'R' => Action::Regenerate,
        _ => Action::Cancel,
    })
}

fn read_key() -> Result<u8> {
    // Prefer /dev/tty so the prompt works even when stdin is piped.
    let mut buf = [0u8; 1];
    if let Ok(mut tty) = std::fs::File::open("/dev/tty") {
        tty.read_exact(&mut buf)?;
        return Ok(buf[0]);
    }
    std::io::stdin().read_exact(&mut buf)?;
    Ok(buf[0])
}
