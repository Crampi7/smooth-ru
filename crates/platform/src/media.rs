//! What is playing, from whichever app plays it.
use crate::image::{self, Pixels};
use crate::Post;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Instant;
use windows::core::*;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Storage::Streams::*;

type Session = GlobalSystemMediaTransportControlsSession;
type Manager = GlobalSystemMediaTransportControlsSessionManager;

#[derive(Clone, Debug)]
pub struct Track {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub cover: Option<Arc<Pixels>>,
    pub playing: bool,
    /// Seconds at the moment `at`.
    pub position: f64,
    pub duration: f64,
    pub at: Instant,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
    /// How many apps offer something to play.
    pub sources: usize,
}
impl Track {
    pub fn now(&self) -> f64 {
        let p = self.position + if self.playing { self.at.elapsed().as_secs_f64() } else { 0.0 };
        if self.duration > 0.0 {
            p.min(self.duration)
        } else {
            p
        }
    }
}
impl PartialEq for Track {
    fn eq(&self, o: &Self) -> bool {
        let same_cover = match (&self.cover, &o.cover) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same_cover
            && (&self.app, &self.title, &self.artist, self.playing, self.duration, self.can_next, self.can_prev, self.can_seek, self.sources)
                == (&o.app, &o.title, &o.artist, o.playing, o.duration, o.can_next, o.can_prev, o.can_seek, o.sources)
            && (self.now() - o.now()).abs() < 1.5
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    /// Sessions came or went; look again.
    Sessions,
    /// Something about the current one changed.
    Changed,
    /// Title or cover changed.
    Song,
    Toggle,
    Next,
    Prev,
    Seek(f64),
    /// Follow the next app that has something to play.
    Other,
    Players,
    Preview(u64, Button),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Previous,
    Play,
    Pause,
    Next,
}

/// Window previews need only the transport state, even for players that are not current.
#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub key: u64,
    pub app: String,
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_prev: bool,
    pub can_next: bool,
}

struct Transport {
    key: u64,
    app: String,
    session: Session,
    token: i64,
}
impl Transport {
    fn new(key: u64, session: Session, tx: &Sender<Cmd>) -> Result<Self> {
        let app = session.SourceAppUserModelId()?.to_string();
        let tx = tx.clone();
        let token = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = tx.send(Cmd::Players);
            Ok(())
        }))?;
        Ok(Self { key, app, session, token })
    }

    fn state(&self) -> Result<Player> {
        let info = self.session.GetPlaybackInfo()?;
        let c = info.Controls()?;
        let playing = info.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
        Ok(Player {
            key: self.key,
            app: self.app.clone(),
            playing,
            can_play_pause: c.IsPlayPauseToggleEnabled()? || if playing { c.IsPauseEnabled()? } else { c.IsPlayEnabled()? },
            can_prev: c.IsPreviousEnabled()?,
            can_next: c.IsNextEnabled()?,
        })
    }

    fn press(&self, button: Button) -> Result<()> {
        let s = &self.session;
        let info = s.GetPlaybackInfo()?;
        let c = info.Controls()?;
        let playing = info.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
        match button {
            Button::Previous if c.IsPreviousEnabled()? => {
                s.TrySkipPreviousAsync()?;
            }
            Button::Next if c.IsNextEnabled()? => {
                s.TrySkipNextAsync()?;
            }
            Button::Pause if playing && c.IsPauseEnabled()? => {
                s.TryPauseAsync()?;
            }
            Button::Play if !playing && c.IsPlayEnabled()? => {
                s.TryPlayAsync()?;
            }
            Button::Play | Button::Pause if playing == (button == Button::Pause) && c.IsPlayPauseToggleEnabled()? => {
                s.TryTogglePlayPauseAsync()?;
            }
            _ => {}
        }
        Ok(())
    }
}
impl Drop for Transport {
    fn drop(&mut self) {
        let _ = self.session.RemovePlaybackInfoChanged(self.token);
    }
}

const TICKS: f64 = 1e7;

fn cover(r: &IRandomAccessStreamReference) -> Option<Pixels> {
    let s = r.OpenReadAsync().ok()?.join().ok()?;
    let n = s.Size().ok()?;
    if n == 0 || n > 20_000_000 {
        return None;
    }
    let rd = DataReader::CreateDataReader(&s.GetInputStreamAt(0).ok()?).ok()?;
    rd.LoadAsync(n as u32).ok()?.join().ok()?;
    let mut b = vec![0u8; n as usize];
    rd.ReadBytes(&mut b).ok()?;
    image::decode(&b, 400).ok()
}

struct Watch {
    session: Session,
    tokens: [i64; 3],
}
impl Watch {
    fn new(session: Session, tx: &Sender<Cmd>) -> Result<Watch> {
        let send = |c: Cmd| {
            let tx = tx.clone();
            move || {
                let _ = tx.send(c);
                Ok(())
            }
        };
        let (a, b, c) = (send(Cmd::Song), send(Cmd::Changed), send(Cmd::Changed));
        let tokens = [
            session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| a()))?,
            session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| b()))?,
            session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| c()))?,
        ];
        Ok(Watch { session, tokens })
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}

// Windows sometimes retains a paused default session after a browser starts.
fn select_source(playing: &[bool], current: Option<usize>, picked: Option<usize>) -> Option<usize> {
    picked.filter(|&i| i < playing.len())
        .or_else(|| current.filter(|&i| playing.get(i) == Some(&true)))
        .or_else(|| playing.iter().position(|&active| active))
        .or_else(|| current.filter(|&i| i < playing.len()))
        .or_else(|| (!playing.is_empty()).then_some(0))
}

pub fn yandex_browser(app: &str) -> bool {
    let lower = app.to_ascii_lowercase();
    lower.contains("yandex") && !lower.contains("music") || lower == "browser.exe"
}

fn display_title(title: &str, app: &str, playing: bool) -> String {
    if !title.trim().is_empty() || !playing {
        return title.trim().to_owned();
    }
    let lower = app.to_ascii_lowercase();
    if yandex_browser(app) {
        return "Яндекс Браузер".into();
    }
    for (id, label) in [("brave", "Brave"), ("chrome", "Chrome"), ("msedge", "Edge"), ("firefox", "Firefox")] {
        if lower.contains(id) { return label.to_owned(); }
    }
    crate::util::file_stem(app)
}

fn read(s: &Session, song: &(String, String, Option<Arc<Pixels>>), sources: usize) -> Result<Track> {
    let i = s.GetPlaybackInfo()?;
    let c = i.Controls().ok();
    let t = s.GetTimelineProperties().ok();
    let playing = i.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let end = t.as_ref().and_then(|t| Some((t.EndTime().ok()?.Duration as f64 - t.StartTime().ok()?.Duration as f64) / TICKS)).unwrap_or_default();
    let position = t.as_ref().and_then(|t| t.Position().ok()).map_or(0.0, |p| p.Duration as f64 / TICKS);
    // The position is as old as its timestamp says.
    let stamp = t.as_ref().and_then(|t| t.LastUpdatedTime().ok()).map_or(0.0, |v| v.UniversalTime as f64 / TICKS) - 11_644_473_600.0;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let age = if playing && stamp > 1e9 { (now - stamp).clamp(0.0, 6.0 * 3600.0) } else { 0.0 };
    let app = s.SourceAppUserModelId()?.to_string();
    Ok(Track {
        title: display_title(&song.0, &app, playing),
        app,
        artist: song.1.clone(),
        cover: song.2.clone(),
        playing,
        position: (position + age).max(0.0),
        duration: end.max(0.0),
        at: Instant::now(),
        can_next: c.as_ref().is_some_and(|c| c.IsNextEnabled().unwrap_or(false)),
        can_prev: c.as_ref().is_some_and(|c| c.IsPreviousEnabled().unwrap_or(false)),
        can_seek: c.as_ref().is_some_and(|c| c.IsPlaybackPositionEnabled().unwrap_or(false)) && end > 0.0,
        sources,
    })
}

pub fn start(post: Post<Option<Track>>, post_players: Post<Vec<Player>>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    crate::util::thread("media", move || {
        let Ok(m) = Manager::RequestAsync().and_then(|a| a.join()) else { return };
        let send = own.clone();
        let _ = m.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
            let _ = send.send(Cmd::Sessions);
            Ok(())
        }));
        let send = own.clone();
        let _ = m.SessionsChanged(&TypedEventHandler::new(move |_, _| {
            let _ = send.send(Cmd::Sessions);
            Ok(())
        }));
        let mut watch: Option<Watch> = None;
        let mut picked: Option<Session> = None;
        let mut retry = Instant::now();
        let mut song = (String::new(), String::new(), None);
        let mut last: Option<Track> = None;
        let mut cmd = Cmd::Sessions;
        let mut transports = Vec::new();
        let mut players = Vec::new();
        let mut sequence = 0;
        let mut all: Vec<Session> = vec![];
        loop {
            if cmd == Cmd::Sessions {
                all = m.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
                // A stale preview click must never control a replacement session.
                transports = all
                    .iter()
                    .filter_map(|s| {
                        sequence += 1;
                        Transport::new(sequence, s.clone(), &own).ok()
                    })
                    .collect();
            }
            if let Cmd::Preview(key, button) = cmd {
                if let Some(p) = transports.iter().find(|p| p.key == key) {
                    let _ = p.press(button);
                }
            }
            if matches!(cmd, Cmd::Sessions | Cmd::Players) {
                let next: Vec<_> = transports.iter().filter_map(|p| p.state().ok()).collect();
                if players != next {
                    players = next;
                    post_players(players.clone());
                }
            }
            if matches!(cmd, Cmd::Sessions | Cmd::Other | Cmd::Players) || watch.is_none() {
                // WinRT can wrap the same media session in different COM objects.
                let index = |session: &Session| all.iter().position(|s| s == session).or_else(|| {
                    let app = session.SourceAppUserModelId().ok()?;
                    all.iter().position(|s| s.SourceAppUserModelId().ok().as_ref() == Some(&app))
                });
                let current = m.GetCurrentSession().ok();
                let playing: Vec<_> = all.iter().map(|s| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).ok()
                    == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)).collect();
                let mut manual = picked.as_ref().and_then(index);
                if cmd == Cmd::Other && all.len() > 1 {
                    let at = watch.as_ref().and_then(|w| index(&w.session)).unwrap_or(0);
                    manual = Some((at + 1) % all.len());
                } else if cmd == Cmd::Players && manual.is_some_and(|i| !playing[i]) && playing.contains(&true) {
                    manual = None;
                }
                picked = manual.map(|i| all[i].clone());
                let chosen = select_source(&playing, current.as_ref().and_then(index), manual)
                    .map(|i| all[i].clone()).or(current);
                let same = matches!((&watch, &chosen), (Some(w), Some(c)) if w.session == *c);
                if !same {
                    song = Default::default();
                    watch = chosen.and_then(|c| Watch::new(c, &own).ok());
                    cmd = Cmd::Song;
                }
            }
            if let Some(w) = &watch {
                let s = &w.session;
                let _ = match cmd {
                    Cmd::Toggle => s.TryTogglePlayPauseAsync().map(|_| ()),
                    Cmd::Next => s.TrySkipNextAsync().map(|_| ()),
                    Cmd::Prev => s.TrySkipPreviousAsync().map(|_| ()),
                    Cmd::Seek(t) => s.TryChangePlaybackPositionAsync((t * TICKS) as i64).map(|_| ()),
                    _ => Ok(()),
                };
                if cmd == Cmd::Song || (song.0.trim().is_empty() && Instant::now() >= retry) {
                    retry = Instant::now() + std::time::Duration::from_secs(3);
                    if let Ok(p) = s.TryGetMediaPropertiesAsync().and_then(|a| a.join()) {
                        let title = p.Title().map(|t| t.to_string()).unwrap_or_default();
                        let artist = p.Artist().map(|t| t.to_string()).unwrap_or_default();
                        let new = p.Thumbnail().ok().and_then(|t| cover(&t));
                        // Keep the same picture object when nothing changed, so nothing is redrawn.
                        let keep = song.0 == title && song.1 == artist && song.2.as_deref() == new.as_ref();
                        if !keep {
                            song = (title, artist, new.map(Arc::new));
                        }
                    }
                }
            } else {
                song = Default::default();
            }
            let now = watch.as_ref().and_then(|w| read(&w.session, &song, all.len()).ok()).filter(|t| !t.title.is_empty());
            if now != last {
                last = now.clone();
                post(now);
            }
            cmd = if watch.is_some() && song.0.trim().is_empty() {
                match rx.recv_timeout(retry.saturating_duration_since(Instant::now())) {
                    Ok(c) => c,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Cmd::Song,
                    Err(_) => break,
                }
            } else {
                match rx.recv() {
                    Ok(c) => c,
                    Err(_) => break,
                }
            };
            // Players announce every change several times over.
            while cmd == Cmd::Changed {
                match rx.try_recv() {
                    Ok(c) => cmd = c,
                    Err(_) => break,
                }
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_beats_paused_default() {
        assert_eq!(select_source(&[false, true], Some(0), None), Some(1));
        assert_eq!(select_source(&[false, true], None, None), Some(1));
        assert_eq!(select_source(&[], None, None), None);
    }
    #[test]
    fn respect_manual_and_current() {
        assert_eq!(select_source(&[true, true], Some(1), None), Some(1));
        assert_eq!(select_source(&[false, true], Some(1), Some(0)), Some(0));
        assert_eq!(select_source(&[false, false], Some(1), None), Some(1));
    }
    #[test]
    fn missing_title_does_not_hide_browser() {
        assert_eq!(display_title("", "Yandex.YandexBrowser", true), "Яндекс Браузер");
        assert_eq!(display_title(" ", "Brave.Browser", true), "Brave");
        assert_eq!(display_title("Song", "Brave.Browser", true), "Song");
        assert_eq!(display_title("", "Brave.Browser", false), "");
    }
}
