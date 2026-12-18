use super::*;
use std::{
    fs::{File, OpenOptions},
    io::Read,
    io::Write,
    path::PathBuf,
};

pub(super) fn valid(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

// Flat records: name length, byte count, UTF-8 leaf name and raw contents.
// Never accept a destination path from the peer.
pub(super) fn pack(paths: Vec<PathBuf>) -> Result<Vec<u8>> {
    anyhow::ensure!((1..=128).contains(&paths.len()), "一次最多复制 128 个文件");
    let mut out = Vec::new();
    for path in paths {
        #[cfg(windows)]
        anyhow::ensure!(
            !path.as_os_str().to_string_lossy().starts_with(r"\") && path.is_absolute(),
            "只支持本地文件"
        );
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("无效文件名")?;
        anyhow::ensure!(valid(name), "不支持此文件名");
        let meta = path.symlink_metadata()?;
        anyhow::ensure!(meta.is_file(), "文件夹和链接请使用文件传输");
        let len = meta.len();
        anyhow::ensure!(
            len <= MAX as u64 && out.len() + 5 + name.len() + len as usize <= MAX,
            "超过 32 MiB，请使用文件传输"
        );
        out.push(name.len() as u8);
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        let start = out.len();
        File::open(path)?.take(len).read_to_end(&mut out)?;
        anyhow::ensure!(out.len() - start == len as usize, "文件已改变");
    }
    Ok(out)
}
pub(super) fn unpack(mut data: &[u8]) -> Result<(tempfile::TempDir, Vec<PathBuf>)> {
    anyhow::ensure!(!data.is_empty() && data.len() <= MAX);
    let dir = tempfile::Builder::new().prefix("gdesk-clip-").tempdir()?;
    let mut paths = Vec::new();
    while !data.is_empty() {
        anyhow::ensure!(paths.len() < 128 && data.len() >= 5);
        let n = data[0] as usize;
        let len = u32::from_be_bytes(data[1..5].try_into()?) as usize;
        data = &data[5..];
        anyhow::ensure!(data.len() >= n && data.len() - n >= len);
        let name = std::str::from_utf8(&data[..n])?;
        anyhow::ensure!(valid(name), "无效文件名");
        let path = dir.path().join(name);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
            .write_all(&data[n..n + len])?;
        paths.push(path);
        data = &data[n + len..];
    }
    Ok((dir, paths))
}
#[test]
fn flat_files_roundtrip_and_reject_unsafe_names() -> Result<()> {
    let src = tempfile::tempdir()?;
    let path = src.path().join("截图.png");
    std::fs::write(&path, [0, 255, 3])?;
    let bytes = pack(vec![path])?;
    let (_dir, paths) = unpack(&bytes)?;
    assert_eq!(std::fs::read(&paths[0])?, [0, 255, 3]);
    assert!(unpack(&bytes[..bytes.len() - 1]).is_err());
    assert!(unpack(&[bytes.clone(), bytes].concat()).is_err());
    for name in ["../a", "..", "a:b", "a\\b", "CON.txt", "LPT1", "a."] {
        assert!(!valid(name));
    }
    Ok(())
}
