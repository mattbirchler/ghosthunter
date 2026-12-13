use std::io::Write;
use std::process::{Command, Stdio};

use crate::error::{Error, Result};

/// Put text on the system clipboard. macOS only, which matches the Keychain use.
pub fn copy_to_clipboard(text: &str) -> Result<()> {
    let mut child = Command::new("pbcopy").stdin(Stdio::piped()).spawn()?;
    child.stdin.take().ok_or_else(|| Error::msg("pbcopy has no stdin"))?.write_all(text.as_bytes())?;
    if child.wait()?.success() { Ok(()) } else { Err(Error::msg("Could not copy to the clipboard.")) }
}

/// Hand a URL to the default browser.
pub fn open_in_browser(url: &str) -> Result<()> {
    let status = Command::new("open").arg(url).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(Error::msg("Could not open the browser.")) }
}
