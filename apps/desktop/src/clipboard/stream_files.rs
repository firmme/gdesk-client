//! Bounded flat-file transfer for the negotiated clipboard file stream.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAGIC: &[u8; 4] = b"GCF1";
const MAX_FILES: usize = 128;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
const IDLE: Duration = Duration::from_secs(20);

fn check_name(name: &str) -> Result<()> {
    ensure!(
        protocol::is_safe_clipboard_filename(name),
        "Unsupported clipboard filename"
    );
    Ok(())
}

fn add_len(total: u64, len: u64) -> Result<u64> {
    total
        .checked_add(len)
        .filter(|n| *n <= MAX_BYTES)
        .context("Clipboard files exceed 2 GiB")
}

fn source(path: &Path) -> Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use std::path::{Component, Prefix};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        ensure!(
            matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_)))
                && path.is_absolute(),
            "Only local file paths are supported"
        );
        // Check ancestors as well as the leaf. The opened handle never follows a leaf reparse point.
        let check = || -> Result<()> {
            for parent in path.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
                let meta = parent.symlink_metadata()?;
                ensure!(
                    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "Clipboard paths cannot traverse reparse points"
                );
            }
            Ok(())
        };
        check()?;
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = f.metadata()?;
        ensure!(
            meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Only regular clipboard files are supported"
        );
        // A parent junction switched during open must not redirect this read to a different path.
        ensure!(
            opened_windows_path_is(&f, path)?,
            "Clipboard source path changed while opening"
        );
        check()?;
        Ok(f)
    }
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::CString,
            os::{
                fd::{AsRawFd, FromRawFd, OwnedFd},
                unix::ffi::OsStrExt,
            },
            path::Component,
        };
        ensure!(
            path.is_absolute(),
            "Only absolute clipboard paths are supported"
        );
        let mut dir: OwnedFd = File::open("/")?.into();
        let mut parts = path.components();
        ensure!(matches!(parts.next(), Some(Component::RootDir)));
        let mut parts = parts.peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(name) = part else {
                anyhow::bail!("Unsupported clipboard path");
            };
            let name = CString::new(name.as_bytes())?;
            let last = parts.peek().is_none();
            let flags = libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK
                | if last { 0 } else { libc::O_DIRECTORY };
            // Each component is relative to the already opened, non-symlink directory.
            let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let next = unsafe { OwnedFd::from_raw_fd(fd) };
            if last {
                let f: File = next.into();
                ensure!(
                    f.metadata()?.is_file(),
                    "Only regular clipboard files are supported"
                );
                return Ok(f);
            }
            dir = next;
        }
        anyhow::bail!("Missing clipboard filename")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        ensure!(
            path.symlink_metadata()?.is_file(),
            "Only regular clipboard files are supported"
        );
        let f = File::open(path)?;
        ensure!(
            f.metadata()?.is_file(),
            "Only regular clipboard files are supported"
        );
        Ok(f)
    }
}

#[cfg(windows)]
fn opened_windows_path_is(f: &File, path: &Path) -> Result<bool> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut actual = vec![0u16; 32768];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            f.as_raw_handle(),
            actual.as_mut_ptr(),
            actual.len() as u32,
            0,
        )
    };
    let len = len as usize;
    if len == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure!(len < actual.len(), "Clipboard source path is too long");
    let expected: Vec<u16> = path.as_os_str().encode_wide().collect();
    let actual = &actual[..len];
    let Some(actual) = actual.strip_prefix(&[92, 92, 63, 92]) else {
        return Ok(false);
    };
    // An exact comparison deliberately fails closed for case/alias variations beyond the drive letter.
    Ok(actual.len() == expected.len()
        && actual
            .first()
            .zip(expected.first())
            .is_some_and(|(a, b)| (*a as u8).eq_ignore_ascii_case(&(*b as u8)))
        && actual.get(1..) == expected.get(1..))
}

/// Validate via the same handle-based rules as transmission; never follow an
/// untrusted link or read file contents just to decide whether to prefetch.
pub(super) fn larger_than(paths: &[PathBuf], threshold: u64) -> Result<bool> {
    ensure!((1..=MAX_FILES).contains(&paths.len()), "请选择 1 到 128 个普通文件");
    let mut total = 0;
    for path in paths {
        total = add_len(total, source(path)?.metadata()?.len())?;
    }
    Ok(total > threshold)
}

/// The caller must finish or shut down the transport's write side after success.
pub(super) async fn send<T: AsyncWrite + Unpin>(
    access: super::FileAccess,
    writer: &mut T,
    paths: Vec<PathBuf>,
    rate_bytes_sec: u64,
    mut update: impl FnMut(usize),
) -> Result<()> {
    ensure!(
        (1..=MAX_FILES).contains(&paths.len()),
        "Select between 1 and 128 regular files"
    );
    let entries = tokio::task::spawn_blocking(move || access.local(|| -> Result<Vec<_>> {
        let mut entries = Vec::with_capacity(paths.len());
        let mut total = 0;
        for path in paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .context("Invalid clipboard filename")?
                .to_owned();
            check_name(&name)?;
            let file = source(&path)?;
            let metadata = file.metadata()?;
            let len = metadata.len();
            total = add_len(total, len)?;
            entries.push((name, len, metadata.modified().ok(), file));
        }
        Ok(entries)
    }))
    .await??;
    writer.write_all(MAGIC).await?;
    writer.write_u16(entries.len() as u16).await?;
    let mut buf = vec![0; CHUNK];
    for (name, len, modified, file) in entries {
        writer.write_u16(name.len() as u16).await?;
        writer.write_u64(len).await?;
        writer.write_all(name.as_bytes()).await?;
        let mut file = tokio::fs::File::from_std(file);
        let mut left = len;
        while left != 0 {
            let n = left.min(CHUNK as u64) as usize;
            file.read_exact(&mut buf[..n])
                .await
                .context("Clipboard file was truncated")?;
            // No catch-up bursts after congestion; no whole-file buffer.
            if rate_bytes_sec != 0 {
                tokio::time::sleep(Duration::from_secs_f64(n as f64 / rate_bytes_sec as f64)).await;
            }
            tokio::time::timeout(IDLE, writer.write_all(&buf[..n])).await??;
            update(n);
            left -= n as u64;
        }
        ensure!(
            file.read(&mut buf[..1]).await? == 0,
            "Clipboard file grew during transfer"
        );
        if let Some(modified) = modified {
            ensure!(
                file.metadata().await?.modified()? == modified,
                "Clipboard file changed during transfer"
            );
        }
    }
    // Success marker distinguishes sender failure after a full-length payload from completion.
    writer.write_all(MAGIC).await?;
    writer.flush().await?;
    Ok(())
}

pub(super) async fn receive<T: AsyncRead + Unpin>(
    access: super::FileAccess,
    reader: &mut T,
    mut update: impl FnMut(usize),
) -> Result<(tempfile::TempDir, Vec<PathBuf>)> {
    let mut marker = [0; MAGIC.len()];
    tokio::time::timeout(IDLE, reader.read_exact(&mut marker)).await??;
    ensure!(&marker == MAGIC, "Invalid clipboard stream");
    let count = tokio::time::timeout(IDLE, reader.read_u16()).await?? as usize;
    ensure!(
        (1..=MAX_FILES).contains(&count),
        "Invalid clipboard file count"
    );
    // Synchronous tempdir creation is small and ensures no detached receiver can keep the directory.
    let dir = access.staging("gdesk-clip-stream-")?;
    let mut paths = Vec::with_capacity(count);
    let mut buf = vec![0; CHUNK];
    let mut total = 0;
    for _ in 0..count {
        let n = tokio::time::timeout(IDLE, reader.read_u16()).await?? as usize;
        ensure!((1..=255).contains(&n), "Invalid clipboard filename length");
        let len = tokio::time::timeout(IDLE, reader.read_u64()).await??;
        total = add_len(total, len)?;
        tokio::time::timeout(IDLE, reader.read_exact(&mut buf[..n])).await??;
        let name = std::str::from_utf8(&buf[..n])?;
        check_name(name)?;
        let path = dir.path().join(name);
        // Exclusive create in private staging: never overwrite a duplicate or follow a planted leaf.
        let mut file = tokio::fs::File::from_std(
            access.local(|| Ok(OpenOptions::new().write(true).create_new(true).open(&path)?))?,
        );
        let mut left = len;
        while left != 0 {
            let n = left.min(CHUNK as u64) as usize;
            tokio::time::timeout(IDLE, reader.read_exact(&mut buf[..n])).await??;
            file.write_all(&buf[..n]).await?;
            update(n);
            left -= n as u64;
        }
        file.flush().await?;
        paths.push(path);
    }
    tokio::time::timeout(IDLE, reader.read_exact(&mut marker)).await??;
    ensure!(&marker == MAGIC, "Clipboard stream is incomplete");
    ensure!(
        tokio::time::timeout(IDLE, reader.read(&mut buf[..1])).await?? == 0,
        "Trailing data in clipboard stream"
    );
    Ok((dir, paths))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn binary_roundtrip_and_zero_length() -> Result<()> {
        let source = tempfile::tempdir()?;
        let parent = source.path().canonicalize()?;
        #[cfg(windows)]
        let parent = PathBuf::from(parent.to_string_lossy().trim_start_matches(r"\\?\"));
        let path = parent.join("图像.bin");
        let empty = parent.join("empty");
        let bytes: Vec<u8> = (0..CHUNK * 2 + 13).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &bytes)?;
        std::fs::write(&empty, [])?;
        let (mut tx, mut rx) = duplex(4096);
        let sent = async {
            send(Default::default(), &mut tx, vec![path, empty], 0, |_| {}).await?;
            tx.shutdown().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (_, (_guard, files)) = tokio::try_join!(sent, receive(Default::default(), &mut rx, |_| {}))?;
        assert_eq!(std::fs::read(&files[0])?, bytes);
        assert_eq!(std::fs::metadata(&files[1])?.len(), 0);
        Ok(())
    }

    fn frame(count: u16, name: &[u8], len: u64, body: &[u8], end: bool) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&count.to_be_bytes());
        bytes.extend_from_slice(&(name.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.extend_from_slice(name);
        bytes.extend_from_slice(body);
        if end {
            bytes.extend_from_slice(MAGIC);
        }
        bytes
    }

    async fn accept(bytes: Vec<u8>) -> bool {
        let (mut tx, mut rx) = duplex(128);
        let write = async {
            let _ = tx.write_all(&bytes).await;
            let _ = tx.shutdown().await;
        };
        let read = async move { receive(Default::default(), &mut rx, |_| {}).await.is_ok() };
        tokio::join!(write, read).1
    }

    #[tokio::test]
    async fn rejects_bad_framing_oversize_and_unsafe_names() {
        assert!(accept(frame(1, b"fine", 1, b"x", true)).await);
        for case in [
            frame(129, b"ignored", 0, b"", true),
            frame(1, b"a", MAX_BYTES + 1, b"", true),
            frame(1, b"a", u64::MAX, b"", true),
            frame(1, b"../a", 0, b"", true),
            frame(1, "COM¹.txt".as_bytes(), 0, b"", true),
            frame(1, &[], 0, b"", true),
            frame(1, &[b'a'; 256], 0, b"", true),
            frame(1, b"a", 2, b"x", false),
            frame(1, b"a", 1, b"x", false),
            [frame(1, b"a", 0, b"", true), vec![0]].concat(),
        ] {
            assert!(!accept(case).await);
        }
        let duplicate = frame(1, b"item", 0, b"", false);
        let mut double = frame(2, b"item", 0, b"", false);
        double.extend_from_slice(&duplicate[6..]);
        double.extend_from_slice(MAGIC);
        assert!(!accept(double).await);
        assert!(add_len(MAX_BYTES, 0).is_ok());
        assert!(add_len(MAX_BYTES, 1).is_err());
    }

    #[tokio::test]
    async fn cancelled_incomplete_stream_is_never_returned() -> Result<()> {
        let (mut tx, mut rx) = duplex(128);
        tx.write_all(&frame(1, b"partial", 16, b"x", false)).await?;
        assert!(
            tokio::time::timeout(Duration::from_millis(25), receive(Default::default(), &mut rx, |_| {}))
                .await
                .is_err()
        );
        // Full payload plus completion marker is still pending until the writer finishes.
        let (mut tx, mut rx) = duplex(128);
        tx.write_all(&frame(1, b"done", 1, b"x", true)).await?;
        assert!(
            tokio::time::timeout(Duration::from_millis(25), receive(Default::default(), &mut rx, |_| {}))
                .await
                .is_err()
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn rejects_symlink_source_and_parent() -> Result<()> {
        use std::os::unix::fs::symlink;
        let work = tempfile::tempdir()?;
        let root = work.path().canonicalize()?;
        let data = root.join("data");
        std::fs::create_dir(&data)?;
        std::fs::write(data.join("file"), b"x")?;
        symlink(data.join("file"), root.join("leaf"))?;
        symlink(data, root.join("alias"))?;
        let (mut tx, _) = duplex(128);
        assert!(
            send(Default::default(), &mut tx, vec![root.join("leaf")], 0, |_| {})
                .await
                .is_err()
        );
        assert!(
            send(Default::default(), &mut tx, vec![root.join("alias/file")], 0, |_| {})
                .await
                .is_err()
        );
        Ok(())
    }
}
