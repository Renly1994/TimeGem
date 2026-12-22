// 检查、下载与换上新版本。
// 新文件先完整下载并核对，下次打开软件（或用户选择重启更新）时才替换，不打断录制。
use crate::{
    resident,
    win::{wide, UPDATED},
};
use std::{
    fs, io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::*, Networking::WinHttp::*, Security::Cryptography::*, UI::WindowsAndMessaging::PostMessageW,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
// 发布页。每次发布附带 TimeGem.exe 和 latest.txt（版本 字节数 SHA-256）。
const HOME: &str = "https://github.com/Renly1994/TimeGem/releases";
const INTERVAL: u64 = 6 * 3600;
const LARGEST: usize = 64 << 20;

// 检查结果，随 UPDATED 消息的 wParam 送回界面；lParam 为 1 表示用户手动检查。
pub const LATEST: usize = 0;
pub const READY: usize = 1;
pub const OFFLINE: usize = 2;
pub const READONLY: usize = 3;
pub const BROKEN: usize = 4;

static STAGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
static BUSY: AtomicBool = AtomicBool::new(false);
static PERCENT: AtomicU32 = AtomicU32::new(0);

// 调试构建可以改用本机地址测试。
fn home() -> String {
    if cfg!(debug_assertions) {
        if let Ok(url) = std::env::var("TIMEGEM_UPDATE") {
            return url;
        }
    }
    HOME.into()
}

fn parse(version: &str) -> Option<[u32; 3]> {
    let mut it = version.split('.').map(|n| n.parse().ok());
    let v = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(v)
}
fn newer(version: &str) -> bool {
    parse(version).is_some_and(|v| Some(v) > parse(VERSION))
}

#[derive(Clone, Debug, PartialEq)]
struct Release {
    version: String,
    size: usize,
    hash: String,
}
impl Release {
    fn decode(text: &str) -> Option<Self> {
        let mut it = text.trim_start_matches('\u{feff}').split_whitespace();
        let (version, size, hash) = (it.next()?, it.next()?.parse().ok()?, it.next()?.to_ascii_lowercase());
        let sound = parse(version).is_some()
            && (1..=LARGEST).contains(&size)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && it.next().is_none();
        sound.then(|| Self { version: version.into(), size, hash })
    }
    fn encode(&self) -> String {
        format!("{} {} {}", self.version, self.size, self.hash)
    }
    fn matches(&self, data: &[u8]) -> bool {
        data.len() == self.size && sha256(data).as_deref() == Some(&self.hash)
    }
}
fn sha256(data: &[u8]) -> Option<String> {
    let mut out = [0u8; 32];
    let status = unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32)
    };
    (status == 0).then(|| out.iter().map(|b| format!("{b:02x}")).collect())
}

// ───────────── 下载 ─────────────

struct Net(*mut core::ffi::c_void);
impl Net {
    fn new(h: *mut core::ffi::c_void) -> io::Result<Self> {
        if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(h)) }
    }
}
impl Drop for Net {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn ok(result: i32) -> io::Result<()> {
    if result == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
// 使用系统代理设置。只允许加密连接；本机测试地址除外。
pub(crate) fn get(url: &str, limit: usize, progress: impl Fn(usize)) -> io::Result<Vec<u8>> {
    let bad = || io::Error::other("更新地址无效");
    let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
    let secure = scheme == "https";
    if !secure && !cfg!(debug_assertions) {
        return Err(bad());
    }
    let (host, path) = rest.split_once('/').ok_or_else(bad)?;
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
        None => (host, if secure { 443 } else { 80 }),
    };
    let agent = wide(&format!("TimeGem/{VERSION}"));
    let (host, path, verb) = (wide(host), wide(&format!("/{path}")), wide("GET"));
    unsafe {
        let session = Net::new(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        ok(WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000))?;
        let link = Net::new(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
        let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
        let request =
            Net::new(WinHttpOpenRequest(link.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), flags))?;
        ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        ok(WinHttpReceiveResponse(request.0, null_mut()))?;
        let (mut status, mut len) = (0u32, 4u32);
        let query = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        ok(WinHttpQueryHeaders(request.0, query, null(), (&raw mut status).cast(), &mut len, null_mut()))?;
        if status != 200 {
            return Err(io::Error::other(format!("服务器返回 {status}")));
        }
        let mut data = Vec::new();
        let mut block = vec![0u8; 32768];
        loop {
            let mut n = 0;
            ok(WinHttpReadData(request.0, block.as_mut_ptr().cast(), block.len() as u32, &mut n))?;
            if n == 0 {
                return Ok(data);
            }
            data.extend_from_slice(&block[..n as usize]);
            if data.len() > limit {
                return Err(io::Error::other("文件大小不符"));
            }
            progress(data.len());
        }
    }
}

// ───────────── 检查 ─────────────

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
// 距离上次成功检查是否已满六小时。系统时间被往回调过也算到期。
pub fn due() -> bool {
    let (last, now) = (resident::checked(), seconds());
    last > now || now - last >= INTERVAL
}
// 正在检查或下载时返回进度。
pub fn busy() -> Option<u32> {
    BUSY.load(Relaxed).then(|| PERCENT.load(Relaxed))
}
fn fetch(manual: bool) -> usize {
    let home = home();
    let Ok(text) = get(&format!("{home}/latest/download/latest.txt"), 1024, |_| {}) else { return OFFLINE };
    let Some(release) = std::str::from_utf8(&text).ok().and_then(Release::decode) else { return BROKEN };
    let result = if !newer(&release.version) {
        LATEST
    } else if ready().as_deref() == Some(&release.version) {
        READY
    } else {
        let url = format!("{home}/download/v{}/TimeGem.exe", release.version);
        let progress = |n: usize| PERCENT.store((n * 100 / release.size) as u32, Relaxed);
        let Ok(data) = get(&url, release.size, progress) else { return OFFLINE };
        if !release.matches(&data) {
            return BROKEN;
        }
        let Ok(files) = Files::here() else { return READONLY };
        files.stage(&release, &data, manual)
    };
    resident::set_checked(seconds());
    result
}
pub fn start(window: HWND, manual: bool) {
    if BUSY.swap(true, Relaxed) {
        return;
    }
    PERCENT.store(0, Relaxed);
    let window = window as isize;
    std::thread::spawn(move || {
        let result = fetch(manual);
        BUSY.store(false, Relaxed);
        unsafe {
            PostMessageW(window as HWND, UPDATED, result, manual as isize);
        }
    });
}

// ───────────── 替换 ─────────────

struct Files {
    exe: PathBuf,
    new: PathBuf,
    old: PathBuf,
}
impl Files {
    fn here() -> io::Result<Self> {
        Ok(Self::of(&std::env::current_exe()?))
    }
    fn of(exe: &Path) -> Self {
        Self { exe: exe.into(), new: exe.with_added_extension("timegem.new"), old: exe.with_added_extension("timegem.old") }
    }
    fn download(&self, data: &[u8]) -> io::Result<()> {
        let mut file = fs::File::create_new(&self.new)?;
        let result = file.write_all(data).and_then(|_| file.sync_all());
        drop(file);
        if result.is_err() {
            let _ = fs::remove_file(&self.new);
        }
        result
    }
    // 下载期间可能关闭自动更新。登记和撤销使用同一把锁，不锁住网络请求。
    fn stage(&self, release: &Release, data: &[u8], manual: bool) -> usize {
        let _guard = STAGING.lock().unwrap();
        if !manual && !resident::update() {
            return LATEST;
        }
        if !matches_file(&self.new, &release.hash) {
            self.discard();
            if self.download(data).is_err() {
                return READONLY;
            }
        }
        if resident::set_staged(&release.encode()).is_err() {
            return READONLY;
        }
        READY
    }
    fn discard(&self) {
        if let Some(release) = staged() {
            let _ = resident::set_staged("");
            if matches_file(&self.new, &release.hash) {
                let _ = fs::remove_file(&self.new);
            }
        }
    }
    fn cleanup(&self, hash: &str) -> bool {
        matches_file(&self.old, hash) && fs::remove_file(&self.old).is_ok()
    }
    // 运行中的程序不能覆盖，但可以改名。任何一步失败都退回原样。
    fn swap(&self) -> io::Result<()> {
        if self.old.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(&self.exe, &self.old)?;
        fs::rename(&self.new, &self.exe).inspect_err(|_| {
            let _ = fs::rename(&self.old, &self.exe);
        })
    }
    fn restore(&self) {
        if fs::rename(&self.exe, &self.new).is_ok() && fs::rename(&self.old, &self.exe).is_ok() {
            let _ = fs::remove_file(&self.new);
        }
    }
}
fn checksum(path: &Path) -> Option<String> {
    let info = fs::symlink_metadata(path).ok()?;
    if !info.is_file() || info.len() > LARGEST as u64 {
        return None;
    }
    sha256(&fs::read(path).ok()?)
}
fn matches_file(path: &Path, hash: &str) -> bool {
    checksum(path).as_deref() == Some(hash)
}
fn staged() -> Option<Release> {
    resident::staged().and_then(|s| Release::decode(&s)).filter(|r| newer(&r.version))
}
// 已经下载好、等待换上的版本。
pub fn ready() -> Option<String> {
    let release = staged()?;
    let size = fs::metadata(Files::here().ok()?.new).ok()?.len();
    (size == release.size as u64).then_some(release.version)
}
pub fn discard() {
    let _guard = STAGING.lock().unwrap();
    if let Ok(files) = Files::here() {
        files.discard();
    }
}
// 换上已下载的版本并启动它。返回 true 时当前进程应当立即退出。
// 必须在没有录制进程、且已经释放单实例锁之后调用。
pub fn apply(args: &[&str]) -> bool {
    let (Some(release), Ok(files)) = (staged(), Files::here()) else { return false };
    if ready().is_none() {
        return false;
    }
    // 安装前再次校验，只有本次备份的旧程序可以在新版正常录制后清理。
    if !matches_file(&files.new, &release.hash) {
        let _ = resident::set_staged("");
        return false;
    }
    let Some(hash) = checksum(&files.exe) else { return false };
    if resident::set_staged("").is_err() || files.swap().is_err() {
        return false;
    }
    if resident::set_backup(&hash).is_err()
        || Command::new(&files.exe).args(args).spawn().is_err()
    {
        files.restore();
        let _ = resident::set_backup("");
        return false;
    }
    true
}
// 新版本已经正常录制，旧文件不再需要。
pub fn settle() {
    if let (Some(hash), Ok(files)) = (resident::backup(), Files::here()) {
        if files.cleanup(&hash) {
            let _ = resident::set_backup("");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn updates_leave_unrelated_files_alone() {
        let f = Files::of(Path::new("时间宝石.exe"));
        assert_ne!(f.old, Path::new("时间宝石.old"));
        assert_ne!(f.new, Path::new("时间宝石.new"));
    }
    #[test]
    fn disabled_auto_update_cancels_pending_downloads_but_allows_manual_checks() {
        let dir = std::env::temp_dir().join(format!("timegem-pending-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let f = Files::of(&dir.join("TimeGem.exe"));
        let r = Release::decode(&format!("9.1.0 3 {HASH}")).unwrap();
        resident::set_update(false).unwrap();
        assert_eq!(f.stage(&r, b"abc", false), LATEST);
        assert!(!f.new.exists() && staged().is_none());
        assert_eq!(f.stage(&r, b"abc", true), READY);
        assert_eq!(staged(), Some(r));
        f.discard();
        assert!(!f.new.exists() && staged().is_none());
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn update_files_are_only_replaced_or_removed_when_identified() {
        let dir = std::env::temp_dir().join(format!("timegem-owned-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let f = Files::of(&dir.join("TimeGem.exe"));
        fs::write(&f.new, "keep").unwrap();
        fs::write(&f.old, "abc").unwrap();
        assert!(f.download(b"abc").is_err());
        assert_eq!(fs::read(&f.new).unwrap(), b"keep");
        assert!(!f.cleanup("wrong"));
        assert!(f.old.exists());
        assert!(f.cleanup(HASH));
        assert!(!f.old.exists());
        fs::remove_file(f.new).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn swap_does_not_overwrite_an_existing_backup() {
        let dir = std::env::temp_dir().join(format!("timegem-backup-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let f = Files::of(&dir.join("TimeGem.exe"));
        fs::write(&f.exe, "1").unwrap();
        fs::write(&f.new, "2").unwrap();
        fs::write(&f.old, "keep").unwrap();
        let result = f.swap();
        let backup = fs::read_to_string(&f.old).unwrap();
        for path in [&f.exe, &f.old, &f.new] {
            if path.exists() {
                fs::remove_file(path).unwrap();
            }
        }
        fs::remove_dir(dir).unwrap();
        assert!(result.is_err());
        assert_eq!(backup, "keep");
    }
    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    #[test]
    fn only_newer_versions_count() {
        let [a, b, c] = parse(VERSION).unwrap();
        assert!(newer(&format!("{a}.{b}.{}", c + 1)) && newer(&format!("{a}.{}.0", b + 1)));
        assert!(!newer(VERSION) && !newer("0.1.99") && !newer("9.9") && !newer("v9.9.9"));
        assert!(parse("0.10.0") > parse("0.9.9"));
    }
    #[test]
    fn release_must_be_complete_and_match() {
        let r = Release::decode(&format!("\u{feff}9.1.0 3 {}\r\n", HASH.to_uppercase())).unwrap();
        assert_eq!(Release::decode(&r.encode()), Some(r.clone()));
        assert!(r.matches(b"abc") && !r.matches(b"abd") && !r.matches(b"ab"));
        for bad in ["", "9.1.0 3", "9.1.0 0 x", "<html> 3 4", &format!("9.1 3 {HASH}"), &format!("9.1.0 99999999999 {HASH}")] {
            assert!(Release::decode(bad).is_none(), "{bad}");
        }
    }
    // 联网测试：加密连接、跳转与下载。cargo test github -- --ignored
    #[test]
    #[ignore]
    fn github() {
        let url = format!("{HOME}/latest/download/latest.txt");
        let data = get(&url, 1024, |_| {}).unwrap();
        let release = Release::decode(std::str::from_utf8(&data).unwrap()).unwrap();
        let exe = format!("{HOME}/download/v{}/TimeGem.exe", release.version);
        let data = get(&exe, release.size, |_| {}).unwrap();
        assert!(data.starts_with(b"MZ") && release.matches(&data));
        assert!(get(&exe, 1000, |_| {}).is_err());
    }
    #[test]
    fn swap_keeps_the_old_program_until_settled() {
        let dir = std::env::temp_dir().join(format!("timegem-swap-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let f = Files::of(&dir.join("时间宝石.exe"));
        let text = |p: &Path| fs::read_to_string(p).unwrap_or_default();
        fs::write(&f.exe, "1").unwrap();
        assert!(f.swap().is_err());
        assert_eq!(text(&f.exe), "1");
        fs::write(&f.new, "2").unwrap();
        f.swap().unwrap();
        assert_eq!((text(&f.exe), text(&f.old)), ("2".into(), "1".into()));
        f.restore();
        assert_eq!(text(&f.exe), "1");
        assert!(!f.new.exists() && !f.old.exists());
        fs::remove_file(&f.exe).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}
