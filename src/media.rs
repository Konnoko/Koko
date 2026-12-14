use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    pub title: String,
    pub playing: bool,
    pub duration_secs: f64,
    pub position_secs: f64,
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
    SeekRatio(f64),
}

// 100-nanosecond intervals between 1601-01-01 (Windows FILETIME) and 1970-01-01 (Unix epoch)
const WIN_TO_UNIX_TICKS: i64 = 116_444_736_000_000_000;

fn current_windows_ticks() -> i64 {
    let unix_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    WIN_TO_UNIX_TICKS + (unix_ns / 100)
}

#[cfg(windows)]
fn ensure_com_mta() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

#[cfg(windows)]
fn is_preferred_music_app(app_id: &str) -> bool {
    let low = app_id.to_ascii_lowercase();
    low.contains("spotify") || low.contains("applemusic") || low.contains("youtube")
}

#[cfg(windows)]
fn is_session_playing(
    session: &windows::Media::Control::GlobalSystemMediaTransportControlsSession,
) -> bool {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus;
    session
        .GetPlaybackInfo()
        .and_then(|p| p.PlaybackStatus())
        .is_ok_and(|s| s == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
}

#[cfg(windows)]
fn pick_session(
    manager: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager,
) -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSession> {
    let current = manager.GetCurrentSession().ok();
    let mut playing = Vec::new();
    if let Ok(sessions) = manager.GetSessions() {
        let count = sessions.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(s) = sessions.GetAt(i) {
                if is_session_playing(&s) {
                    playing.push(s);
                }
            }
        }
    }
    for s in &playing {
        if let Ok(id) = s.SourceAppUserModelId() {
            if is_preferred_music_app(&id.to_string()) {
                return Some(s.clone());
            }
        }
    }
    if let Some(ref cur) = current {
        if is_session_playing(cur) {
            return current;
        }
    }
    playing.into_iter().next().or(current)
}

#[cfg(windows)]
pub fn read_system_media() -> Option<MediaInfo> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;

    ensure_com_mta();

    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .ok()?
        .get()
        .ok()?;
    let session = pick_session(&manager)?;
    let playing = is_session_playing(&session);
    let props = session.TryGetMediaPropertiesAsync().ok()?.get().ok()?;
    let title = props.Title().ok()?.to_string();
    let artist = props.Artist().ok().map(|s| s.to_string()).unwrap_or_default();
    let display = if title.is_empty() && artist.is_empty() {
        return None;
    } else if artist.is_empty() {
        title
    } else if title.is_empty() {
        artist
    } else {
        format!("{title} - {artist}")
    };

    let timeline = session.GetTimelineProperties().ok()?;
    let start = timeline.StartTime().ok()?.Duration as f64 / 10_000_000.0;
    let end = timeline.EndTime().ok()?.Duration as f64 / 10_000_000.0;
    let pos = timeline.Position().ok()?.Duration as f64 / 10_000_000.0;
    let duration_secs = (end - start).max(0.0);

    let mut position_secs = (pos - start).max(0.0);
    if playing && duration_secs > 0.0 {
        if let Ok(last_updated) = timeline.LastUpdatedTime() {
            let lu_ticks = last_updated.UniversalTime;
            if lu_ticks > 0 {
                let elapsed = (current_windows_ticks() - lu_ticks) as f64 / 10_000_000.0;
                if elapsed > 0.0 && elapsed < duration_secs {
                    position_secs += elapsed;
                }
            }
        }
    }
    if duration_secs > 0.0 {
        position_secs = position_secs.clamp(0.0, duration_secs);
    }

    Some(MediaInfo {
        title: display,
        playing,
        duration_secs,
        position_secs,
    })
}

#[cfg(windows)]
pub fn send_media_command(cmd: MediaCommand, current_duration: f64) {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;

    ensure_com_mta();

    let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
        return;
    };
    let Ok(manager) = op.get() else { return };
    let Some(session) = pick_session(&manager) else {
        return;
    };

    match cmd {
        MediaCommand::TogglePlayPause => {
            if let Ok(req) = session.TryTogglePlayPauseAsync() {
                let _ = req.get();
            }
        }
        MediaCommand::Next => {
            if let Ok(req) = session.TrySkipNextAsync() {
                let _ = req.get();
            }
        }
        MediaCommand::Previous => {
            if let Ok(req) = session.TrySkipPreviousAsync() {
                let _ = req.get();
            }
        }
        MediaCommand::SeekRatio(ratio) => {
            let start_ticks = session
                .GetTimelineProperties()
                .and_then(|t| t.StartTime())
                .map(|t| t.Duration)
                .unwrap_or(0);
            let ticks =
                start_ticks + (ratio.clamp(0.0, 1.0) * current_duration * 10_000_000.0) as i64;
            if let Ok(req) = session.TryChangePlaybackPositionAsync(ticks) {
                let _ = req.get();
            }
        }
    }
}

#[cfg(not(windows))]
pub fn read_system_media() -> Option<MediaInfo> {
    None
}

#[cfg(not(windows))]
pub fn send_media_command(_cmd: MediaCommand, _current_duration: f64) {}
