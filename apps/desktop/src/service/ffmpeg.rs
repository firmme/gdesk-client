use super::*;
use std::{fs, io::Read, path::Path};
use windows_sys::Win32::UI::Controls::Dialogs::*;

const SHIM: &str = "选中了转发器，无法解析到真实 FFmpeg，请选择 apps 目录下的静态版 ffmpeg.exe";
const MISSING: &str = "找不到 FFmpeg，请选择可信的静态版 ffmpeg.exe";

fn shim_target(sidecar: &Path) -> Result<PathBuf> {
    let mut bytes = Vec::new();
    fs::File::open(sidecar)?
        .take(65537)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 65536, "shim 文件过大");
    let text = if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        anyhow::ensure!(body.len() % 2 == 0, "无效的 UTF-16");
        String::from_utf16(
            &body
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>(),
        )?
    } else {
        String::from_utf8(bytes)?
    };
    let value = text
        .trim_start_matches('\u{feff}')
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("path")
                .then(|| value.trim().trim_matches('"'))
        })
        .context("缺少 path")?;
    let target = Path::new(value);
    anyhow::ensure!(
        !value.is_empty() && !value.contains(['"', '\0']),
        "无效的 path"
    );
    Ok(sidecar.parent().unwrap().join(target))
}

fn is_shims(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|p| p.eq_ignore_ascii_case("shims"))
}

// A launcher copied out of Scoop can have lost both its directory and its sidecar.
fn detached_shim(path: &Path) -> Result<bool> {
    if fs::metadata(path)?.len() > 1024 * 1024 {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(1024 * 1024)
        .read_to_end(&mut bytes)?;
    let message = "Cannot open shim file";
    let wide_message: Vec<_> = message.encode_utf16().flat_map(u16::to_le_bytes).collect();
    Ok(bytes
        .windows(message.len())
        .any(|b| b == message.as_bytes())
        || bytes.windows(wide_message.len()).any(|b| b == wide_message))
}

pub(super) fn resolve(path: &Path) -> Result<PathBuf> {
    anyhow::ensure!(
        path.is_absolute() && path.is_file(),
        "{MISSING} ({})",
        path.display()
    );
    let mut candidate = path.to_owned();
    // Never run a launcher to discover its target. Bound cycles and broken chains.
    for _ in 0..8 {
        let sidecar = candidate.with_extension("shim");
        if sidecar.try_exists().context(SHIM)? {
            candidate = shim_target(&sidecar).context(SHIM)?;
            anyhow::ensure!(candidate.is_absolute() && candidate.is_file(), "{SHIM}");
            continue;
        }
        anyhow::ensure!(!is_shims(&candidate), "{SHIM}");
        anyhow::ensure!(
            candidate
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
            "请选择 FFmpeg 的 EXE 文件"
        );
        let real = candidate.canonicalize().context(MISSING)?;
        if real != candidate
            && (is_shims(&real) || real.with_extension("shim").try_exists().context(SHIM)?)
        {
            candidate = real;
            continue;
        }
        anyhow::ensure!(!detached_shim(&real)?, "{SHIM}");
        return Ok(real);
    }
    anyhow::bail!("{SHIM}")
}

fn search(dirs: impl Iterator<Item = PathBuf>) -> Result<PathBuf> {
    let mut error = anyhow::anyhow!(MISSING);
    for dir in dirs.filter(|dir| dir.is_absolute()) {
        let path = dir.join("ffmpeg.exe");
        if path.is_file() {
            match resolve(&path) {
                Ok(real) => return Ok(real),
                Err(e) => error = e,
            }
        }
    }
    Err(error)
}

pub fn find_ffmpeg() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if is_service_mode() || crate::desktop::is_system() {
        let path = exe.with_file_name("ffmpeg.exe");
        anyhow::ensure!(path.is_file(), "找不到服务目录中的 FFmpeg，请重装服务");
        return Ok(path);
    }
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    search(
        std::iter::once(exe.parent().unwrap().to_owned())
            .chain(std::env::split_paths(&dirs))
            .chain(local_root().ok().map(|p| p.join(r"Microsoft\WinGet\Links"))),
    )
}

const WINGET_ARGS: &[&str] = &[
    "install",
    "--id",
    "Gyan.FFmpeg.Essentials",
    "--exact",
    "--source",
    "winget",
    "--scope",
    "user",
    "--accept-package-agreements",
    "--accept-source-agreements",
    "--disable-interactivity",
];

fn local_root() -> Result<PathBuf> {
    let path = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    path.filter(|p| p.is_absolute())
        .context("无法定位 Windows 本地应用目录")
}

fn winget_link(local: &Path) -> PathBuf {
    local.join(r"Microsoft\WinGet\Links\ffmpeg.exe")
}

pub fn install_ffmpeg_with_winget() -> Result<PathBuf> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    anyhow::ensure!(
        !is_service_mode() && !crate::desktop::is_system() && !crate::admin::elevated(),
        "请以普通用户运行 GDesk 后再安装 FFmpeg"
    );
    let local = local_root()?;
    let winget = local.join(r"Microsoft\WindowsApps\winget.exe");
    let mut child = Command::new(winget)
        .args(WINGET_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("无法启动 WinGet，请安装或更新 Windows 的「应用安装程序」，也可手动选择 FFmpeg")?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                anyhow::bail!("WinGet 安装超时，请检查网络，或手动选择 FFmpeg");
            }
        }
    };
    anyhow::ensure!(
        status.success(),
        "WinGet 安装未完成（{status}），请检查网络或手动安装"
    );
    let path = resolve(&winget_link(&local)).with_context(|| {
        format!("WinGet 返回 {status}，没有找到已安装的 FFmpeg；请检查网络或手动安装")
    })?;
    // The portably installed executable is reached through WinGet's link, not this
    // process's potentially stale PATH. Test its real H.264 output before claiming success.
    let scratch = tempfile::tempdir()?;
    probe_output(&path, &scratch.path().join("probe.h264"))
        .context("已找到 FFmpeg，但 H.264 编码测试失败")?;
    Ok(path)
}

pub(super) fn choose(reason: &anyhow::Error) -> Result<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let title = wide(&reason.to_string());
    let filter = wide("FFmpeg (ffmpeg.exe)\0ffmpeg.exe\0可执行文件 (*.exe)\0*.exe\0");
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrTitle: title.as_ptr(),
        lpstrFile: buf.as_mut_ptr(),
        nMaxFile: buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        anyhow::ensure!(code == 0, "打开文件选择器失败 ({code})");
        anyhow::bail!("已取消选择，服务未更改");
    }
    let path = PathBuf::from(String::from_utf16(
        &buf[..buf.iter().position(|&c| c == 0).unwrap()],
    )?);
    resolve(&path)
}

fn has_idr(bytes: &[u8]) -> bool {
    bytes
        .windows(5)
        .any(|n| n[..3] == [0, 0, 1] && n[3] & 0x9f == 5)
}

pub(super) fn probe(path: &Path) -> Result<()> {
    probe_output(path, &path.parent().unwrap().join("probe.h264"))
}

fn probe_output(path: &Path, output: &Path) -> Result<()> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0);
        }
    }
    let dir = path.parent().unwrap();
    let file = fs::File::create_new(output)?;
    let _cleanup = Cleanup(output);
    // Redirect to a file so a full pipe cannot deadlock the timeout loop.
    let mut child = Command::new(path)
        .current_dir(dir)
        .env_remove("PATH")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(Stdio::null())
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=128x72:r=1",
            "-frames:v",
            "1",
            "-pix_fmt",
            "nv12",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-f",
            "h264",
            "pipe:1",
        ])
        .spawn()
        .with_context(|| format!("无法启动 {}", path.display()))?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                anyhow::ensure!(
                    status.success(),
                    "进程退出 ({status})，请使用含 libx264 的静态版"
                );
                let mut bytes = Vec::new();
                fs::File::open(output)?
                    .take(1024 * 1024)
                    .read_to_end(&mut bytes)?;
                anyhow::ensure!(has_idr(&bytes), "未输出 H.264 关键帧");
                fs::remove_file(output)?;
                return Ok(());
            }
            Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(30))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                anyhow::bail!("编码测试超时");
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("UDPHole 测试 {:032x}", rand::random::<u128>()));
        fs::create_dir(&dir)?;
        let result = test(&dir);
        fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn scoop_and_fallback() -> Result<()> {
        fixture(|root| {
            let shims = root.join("shims");
            let bin = root.join("apps/ffmpeg/current/bin");
            fs::create_dir(&shims)?;
            fs::create_dir_all(&bin)?;
            let shim = shims.join("ffmpeg.exe");
            let real = bin.join("ffmpeg.exe");
            let metadata = shim.with_extension("shim");
            assert!(
                search([shims.clone()].into_iter())
                    .unwrap_err()
                    .to_string()
                    .contains("找不到")
            );
            fs::write(&shim, b"launcher")?;
            fs::write(&real, b"Cannot open shim file for read.")?;
            assert!(
                resolve(&real)
                    .unwrap_err()
                    .to_string()
                    .contains("选中了转发器")
            );
            fs::write(&real, b"encoder")?;
            assert!(
                resolve(&shim)
                    .unwrap_err()
                    .to_string()
                    .contains("选中了转发器")
            );
            fs::write(&metadata, "path = missing.exe")?;
            assert_eq!(search([shims, bin].into_iter())?, real.canonicalize()?);
            fs::write(&metadata, "path = ffmpeg.exe")?;
            assert!(resolve(&shim).is_err());
            let text = format!("\u{feff}path = \"{}\"\r\nargs = ignore", real.display());
            fs::write(&metadata, &text)?;
            assert_eq!(resolve(&shim)?, real.canonicalize()?);
            fs::write(
                &metadata,
                text.encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>(),
            )?;
            assert_eq!(resolve(&shim)?, real.canonicalize()?);
            Ok(())
        })
    }

    #[test]
    fn invalid_exe_fails_probe() -> Result<()> {
        fixture(|root| {
            let media = root.join("ffmpeg.exe");
            fs::write(&media, b"not a PE file")?;
            assert!(probe(&media).is_err());
            Ok(())
        })
    }

    #[test]
    fn winget_install_is_exact_user_scoped_and_keeps_hash_verification() {
        assert!(
            WINGET_ARGS
                .windows(2)
                .any(|w| w == ["--id", "Gyan.FFmpeg.Essentials"])
        );
        assert!(WINGET_ARGS.windows(2).any(|w| w == ["--source", "winget"]));
        assert!(WINGET_ARGS.windows(2).any(|w| w == ["--scope", "user"]));
        assert!(WINGET_ARGS.contains(&"--exact"));
        assert!(!WINGET_ARGS.contains(&"--ignore-security-hash"));
        assert!(!WINGET_ARGS.contains(&"--force"));
    }

    #[test]
    fn winget_link_does_not_require_a_path_refresh() -> Result<()> {
        fixture(|root| {
            let link = winget_link(root);
            fs::create_dir_all(link.parent().unwrap())?;
            fs::write(&link, b"stand-in for a WinGet portable binary")?;
            assert_eq!(
                search([link.parent().unwrap().to_owned()].into_iter())?,
                link.canonicalize()?
            );
            Ok(())
        })
    }

    #[test]
    fn requires_encoded_frame() {
        assert!(!has_idr(&[]));
        assert!(!has_idr(&[0, 0, 1, 0x67]));
        assert!(has_idr(&[0, 0, 0, 1, 0x65, 0x88]));
    }

    #[test]
    #[ignore = "requires FFmpeg with libx264"]
    fn encoder_probe() -> Result<()> {
        fixture(|root| {
            let source = find_ffmpeg()?;
            let shims = root.join("shims");
            fs::create_dir(&shims)?;
            fs::write(shims.join("ffmpeg.exe"), b"launcher")?;
            fs::write(
                shims.join("ffmpeg.shim"),
                format!("path = \"{}\"", source.display()),
            )?;
            let media = root.join("ffmpeg.exe");
            fs::copy(search([shims].into_iter())?, &media)?;
            probe(&media)?;
            assert!(!root.join("probe.h264").exists());
            Ok(())
        })
    }
}
