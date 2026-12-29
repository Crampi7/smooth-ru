//! Only stable releases from the Smooth RU fork. Never install on a timer.
use crate::{app::App, jobs::Msg, views::topic};
use smooth_platform::{util, web};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;

const API: &str = "https://api.github.com/repos/Crampi7/smooth-ru/releases/latest";
const ROOT: &str = "https://github.com/Crampi7/smooth-ru/releases/download";
const FILE: &str = "Smooth-RU-Setup.exe";
const LIMIT: usize = 32 << 20;

#[derive(Debug)]
pub struct Release {
    pub tag: String,
    size: usize,
    hash: String,
}
#[derive(Debug)]
pub enum Status {
    Idle, Checking, Current, Ready(Release), Downloading, Started, Error(&'static str),
}
impl Status {
    pub fn available(&self) -> bool { matches!(self, Self::Ready(_)) }
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for n in &mut v {
        let field = parts.next()?;
        *n = field.parse().ok()?;
        if n.to_string() != field { return None; }
    }
    parts.next().is_none().then_some(v)
}

fn parse(data: &str, current: &str) -> Option<Status> {
    let doc: serde_json::Value = serde_json::from_str(data).ok()?;
    if doc["draft"] != false || doc["prerelease"] != false { return None; }
    let tag = doc["tag_name"].as_str()?;
    if version(tag.strip_prefix('v')?)? <= version(current)? { return Some(Status::Current); }
    let asset = doc["assets"].as_array()?.iter().find(|a| a["name"] == FILE)?;
    let size = usize::try_from(asset["size"].as_u64()?).ok()?;
    let hash = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    if !(1..=LIMIT).contains(&size) || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Status::Ready(Release { tag: tag.into(), size, hash: hash.to_ascii_lowercase() }))
}

fn verified(v: &Release, bytes: &[u8]) -> bool {
    bytes.len() == v.size && bytes.starts_with(b"MZ") && util::sha256(bytes) == v.hash
}

fn download(v: &Release) -> Result<Vec<u8>, &'static str> {
    let url = format!("{ROOT}/{}/{FILE}", v.tag);
    let bytes = web::fetch(&url, v.size, |_| {}).map_err(|_| "Ошибка загрузки с GitHub")?;
    if !verified(v, &bytes) { return Err("Файл не прошёл проверку SHA-256"); }
    Ok(bytes)
}

fn launch(v: Release) -> Result<Status, &'static str> {
    let bytes = download(&v)?;
    let dir = util::data_dir().join("releases").join(&v.tag);
    let path = dir.join(FILE);
    let err = "Не удалось сохранить установщик";
    std::fs::create_dir_all(&dir).map_err(|_| err)?;
    if !path.exists() {
        let mut f = std::fs::OpenOptions::new().create_new(true).write(true).share_mode(0).open(&path).map_err(|_| err)?;
        if f.write_all(&bytes).and_then(|_| f.sync_all()).is_err() {
            drop(f);
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }
    }
    // Preserve Windows download checks. Lock against replacement while handing off to Explorer.
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).map_err(|_| err)?;
    if f.metadata().map_err(|_| err)?.len() != v.size as u64 { return Err(err); }
    let mut saved = Vec::new();
    std::io::Read::read_to_end(&mut f, &mut saved).map_err(|_| err)?;
    if !verified(&v, &saved) { return Err("Проверка сохранённого файла не прошла"); }
    let name = path.to_str().ok_or(err)?;
    std::fs::write(format!("{name}:Zone.Identifier"), b"[ZoneTransfer]\r\nZoneId=3\r\n").map_err(|_| err)?;
    if !util::open(name) { return Err("Запуск отменён или заблокирован"); }
    Ok(Status::Started)
}

impl App {
    pub fn update_ru(&mut self, manual: bool) {
        use Status::*;
        if self.run.hands_off || matches!(self.st.release, Checking | Downloading) { return; }
        let install = manual && self.st.release.available();
        let old = std::mem::replace(&mut self.st.release, if install { Downloading } else { Checking });
        self.dirty |= topic::VIEW;
        let link = self.link.clone();
        util::thread("smooth-ru-release", move || {
            let status = match old {
                Ready(v) if install => launch(v).unwrap_or_else(Error),
                _ => web::get(API).ok().and_then(|s| parse(&s, env!("CARGO_PKG_VERSION")))
                    .unwrap_or_else(|| if old.available() { old } else { Error("Не удалось проверить GitHub") }),
            };
            link.send(Msg::Release(status));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_new_stable_verified_releases() {
        let data = b"MZtest";
        let doc = serde_json::json!({"tag_name":"v0.5.23","draft":false,"prerelease":false,
            "assets":[{"name":FILE,"size":data.len(),"digest":format!("sha256:{}",util::sha256(data))}]}).to_string();
        let Some(Status::Ready(v)) = parse(&doc, "0.5.9") else { panic!() };
        assert!(verified(&v,data));
        assert!(!verified(&v,b"MZfake"));
        assert!(!verified(&v,b"MZ"));
        for current in ["0.5.23","0.6.0"] { assert!(matches!(parse(&doc,current),Some(Status::Current))); }
        for bad in ["v0.5.23-beta","../malicious","v0.5.23.1","v+1.0.0"] {
            assert!(parse(&doc.replace("v0.5.23",bad),"0.5.9").is_none());
        }
        assert!(parse(&doc.replace("false","true"),"0.5.9").is_none());
        assert!(parse(&doc.replace("sha256:","other:"),"0.5.9").is_none());
    }

    #[test]
    #[ignore = "requires live GitHub access, never launches the installer"]
    fn check_public_ru_download() {
        let Some(Status::Ready(v)) = parse(&web::get(API).unwrap(),"0.0.0") else { panic!() };
        download(&v).unwrap();
    }
}
