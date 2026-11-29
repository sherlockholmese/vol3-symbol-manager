use crate::sources::USER_AGENT;
use crate::ui;
use anyhow::{Context, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub enum Download {
    Installed(PathBuf),
    AlreadyPresent(PathBuf),
}

pub fn download_symbol(url: &str, dest_dir: &Path, symbol_path: &str) -> Result<Download> {
    let filename = Path::new(symbol_path)
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Cannot determine a file name from {}", symbol_path))?;
    let dest_file = dest_dir.join(filename);

    if dest_file.exists() {
        return Ok(Download::AlreadyPresent(dest_file));
    }

    let client = reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(1800))
        .build()?;
    let mut resp = client
        .get(url)
        .send()
        .with_context(|| format!("Download failed for {}", url))?;

    if !resp.status().is_success() {
        return Err(ui::user_error(
            format!("Download failed with HTTP {}", resp.status()),
            Some(url),
        ));
    }

    let pb = ui::download_bar(resp.content_length());

    // Write to an unpredictable temporary file in the destination directory
    // and rename on success, so a failed download never leaves a truncated
    // symbol behind and nobody can pre-create or race the temporary name.
    let mut tmp = tempfile::NamedTempFile::new_in(dest_dir).with_context(|| {
        format!(
            "Cannot create a temporary file in {}",
            dest_dir.display()
        )
    })?;
    let tmp_path = tmp.path().to_path_buf();
    let mut head = [0u8; 6];
    let mut head_len = 0;
    let written = (|| -> Result<()> {
        let file = tmp.as_file_mut();
        let mut buf = [0u8; 16384];
        loop {
            let n = resp
                .read(&mut buf)
                .context("Connection lost during download")?;
            if n == 0 {
                break;
            }
            if head_len < head.len() {
                let take = n.min(head.len() - head_len);
                head[head_len..head_len + take].copy_from_slice(&buf[..take]);
                head_len += take;
            }
            file.write_all(&buf[..n])
                .with_context(|| format!("Cannot write {}", tmp_path.display()))?;
            pb.inc(n as u64);
        }
        check_symbol_content(filename.to_string_lossy().as_ref(), &head[..head_len])
            .with_context(|| format!("Download from {url} is not usable"))?;
        Ok(())
    })();
    pb.finish_and_clear();

    written?;

    // Downloaded symbols must be readable like generated ones, including by a
    // Volatility run under another account.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o644))?;
    }

    tmp.persist(&dest_file)
        .map_err(|err| err.error)
        .with_context(|| format!("Cannot move to {}", dest_file.display()))?;

    Ok(Download::Installed(dest_file))
}

/// Reject answers that are not symbol files at all, such as the HTML error
/// page a misbehaving proxy or CDN returns with HTTP 200.
fn check_symbol_content(filename: &str, head: &[u8]) -> Result<()> {
    if filename.ends_with(".json.xz") {
        expect_magic(filename, "xz", head, &[0xFD, b'7', b'z', b'X', b'Z', 0x00])
    } else if filename.ends_with(".json.gz") {
        expect_magic(filename, "gzip", head, &[0x1F, 0x8B])
    } else if filename.ends_with(".json") {
        let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
        match head.iter().find(|b| !b.is_ascii_whitespace()) {
            Some(b'{') => Ok(()),
            _ => Err(anyhow::anyhow!(
                "{filename} does not contain JSON; the URL may point to an error page"
            )),
        }
    } else {
        Ok(())
    }
}

fn expect_magic(filename: &str, kind: &str, head: &[u8], magic: &[u8]) -> Result<()> {
    if head.starts_with(magic) {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "{filename} does not start with the {kind} magic bytes; the URL may point to an error page"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_real_symbol_content_and_rejects_error_pages() {
        assert!(check_symbol_content("a.json.xz", &[0xFD, b'7', b'z', b'X', b'Z', 0x00]).is_ok());
        assert!(check_symbol_content("a.json.xz", b"<html>").is_err());
        assert!(check_symbol_content("a.json.xz", b"").is_err());
        assert!(check_symbol_content("a.json.gz", &[0x1F, 0x8B, 0x08]).is_ok());
        assert!(check_symbol_content("a.json.gz", b"<html>").is_err());
        assert!(check_symbol_content("a.json", b"  \n{\"a\":1}").is_ok());
        assert!(check_symbol_content("a.json", b"\xEF\xBB\xBF{}").is_ok());
        assert!(check_symbol_content("a.json", b"<!DOCTYPE html>").is_err());
        // Unknown extensions are not checked.
        assert!(check_symbol_content("a.txt", b"anything").is_ok());
    }
}
