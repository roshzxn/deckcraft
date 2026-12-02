//! Multi-monitor detection and presentation viewport coordinate calculation and routing.

use craft::behavior::{Monitor, MonitorKey};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn default_scale() -> f32 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub name: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_scale")]
    pub scale: f32,
}

impl MonitorInfo {
    fn from_craft(m: &Monitor, index: usize, has_origin_zero: bool) -> Self {
        let primary = if has_origin_zero { m.pos_px == [0, 0] } else { index == 0 };
        Self {
            name: m.key.name.clone(),
            primary,
            x: m.pos_px[0],
            y: m.pos_px[1],
            width: m.size_px[0].max(1),
            height: m.size_px[1].max(1),
            scale: if m.scale.is_finite() && m.scale > 0.0 { m.scale } else { 1.0 },
        }
    }

    fn effective_scale(&self, fallback: f32) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else if fallback.is_finite() && fallback > 0.0 {
            fallback
        } else {
            1.0
        }
    }
}

const CACHE_TTL: Duration = Duration::from_secs(1);

fn os_monitor_cache() -> &'static Mutex<Option<(Instant, Vec<MonitorInfo>)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, Vec<MonitorInfo>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Drop the cached Linux OS monitor list so hot-plugged displays are re-queried immediately.
pub fn invalidate_cache() {
    if let Ok(mut guard) = os_monitor_cache().lock() {
        *guard = None;
    }
}

/// Query connected monitors using `xrandr --listmonitors` and GNOME Mutter DBus fallback on Linux.
fn query_linux_monitors() -> Vec<MonitorInfo> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if cfg!(test) {
            return Vec::new();
        }
        let mut monitors = query_xrandr_monitors();
        if monitors.len() <= 1 && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty()) {
            let wayland_monitors = query_mutter_monitors();
            if wayland_monitors.len() > monitors.len() {
                monitors = wayland_monitors;
            }
        }
        monitors
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        Vec::new()
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn query_xrandr_monitors() -> Vec<MonitorInfo> {
    let mut monitors = Vec::new();
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return monitors;
    }
    if let Ok(output) = std::process::Command::new("xrandr").arg("--listmonitors").output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines().skip(1) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 4 {
                let name = parts.last().copied().unwrap_or_default().to_string();
                let is_primary = parts[1].contains('*');
                let geom = parts[2];
                if let Some((w, h, x, y)) = parse_geometry(geom) {
                    monitors.push(MonitorInfo { name, primary: is_primary, x, y, width: w, height: h, scale: 1.0 });
                }
            }
        }
    }
    monitors
}

#[cfg(all(unix, not(target_os = "macos")))]
fn query_mutter_monitors() -> Vec<MonitorInfo> {
    let Ok(output) = std::process::Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.gnome.Mutter.DisplayConfig",
            "--object-path",
            "/org/gnome/Mutter/DisplayConfig",
            "--method",
            "org.gnome.Mutter.DisplayConfig.GetCurrentState",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_mutter_state(&text)
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_mutter_state(text: &str) -> Vec<MonitorInfo> {
    // Locate the logical monitors list after the physical monitors array `)], [(`.
    let Some(split) = text.find(")], [(") else {
        return Vec::new();
    };
    let rest = &text[split + 4..];
    // Collect physical current mode resolutions from the first section as connector -> (w, h)
    let physical = parse_mutter_resolutions(&text[..split + 2]);
    let mut out = Vec::new();
    let mut idx = 0;
    while let Some(rel) = rest[idx..].find('(') {
        let start = idx + rel + 1;
        // Skip inner tuples like `[('eDP-1', ...)]` by parsing only top-level logical monitor tuples
        let slice = &rest[start..];
        let Some(bracket) = slice.find("[(") else {
            break;
        };
        let header = &slice[..bracket];
        let after_bracket = &slice[bracket + 2..];
        let Some(quote1) = after_bracket.find('\'') else {
            idx = start;
            continue;
        };
        let Some(quote2) = after_bracket[quote1 + 1..].find('\'') else {
            idx = start;
            continue;
        };
        let name = after_bracket[quote1 + 1..quote1 + 1 + quote2].to_string();
        let fields: Vec<&str> = header.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        if fields.len() >= 5
            && let (Ok(x), Ok(y), Ok(scale)) = (fields[0].parse::<i32>(), fields[1].parse::<i32>(), fields[2].parse::<f32>())
        {
            let primary = fields[4] == "true";
            let (width, height) = physical.iter().find(|(c, _, _)| c == &name).map_or((1920, 1080), |(_, w, h)| (*w, *h));
            out.push(MonitorInfo { name, primary, x, y, width, height, scale });
        }
        if let Some(end_entry) = slice.find("), (") {
            idx = start + end_entry + 2;
        } else {
            break;
        }
    }
    out
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_mutter_resolutions(section: &str) -> Vec<(String, u32, u32)> {
    let mut res = Vec::new();
    let mut pos = 0;
    while let Some(rel) = section[pos..].find("(('") {
        let start = pos + rel + 3;
        let Some(q_end) = section[start..].find('\'') else {
            break;
        };
        let connector = section[start..start + q_end].to_string();
        let tail = &section[start + q_end..];
        if let Some(cur) = tail.find("'is-current': <true>") {
            // Find the mode tuple right before `'is-current': <true>`
            let before = &tail[..cur];
            if let Some(mode_start) = before.rfind("('") {
                let mode_slice = &before[mode_start + 2..];
                if let Some(at_pos) = mode_slice.find('@') {
                    let dims = &mode_slice[..at_pos];
                    if let Some((w_s, h_s)) = dims.split_once('x')
                        && let (Ok(w), Ok(h)) = (w_s.parse::<u32>(), h_s.parse::<u32>())
                    {
                        res.push((connector, w, h));
                    }
                }
            }
        }
        pos = start + q_end;
    }
    res
}

fn detect_linux_monitors_cached() -> Vec<MonitorInfo> {
    if cfg!(test) {
        return Vec::new();
    }
    let now = Instant::now();
    if let Ok(guard) = os_monitor_cache().lock()
        && let Some((ts, cached)) = guard.as_ref()
        && now.duration_since(*ts) < CACHE_TTL
    {
        return cached.clone();
    }
    let fresh = query_linux_monitors();
    if let Ok(mut guard) = os_monitor_cache().lock() {
        *guard = Some((now, fresh.clone()));
    }
    fresh
}

fn convert_host_monitors(host_monitors: &[Monitor]) -> Vec<MonitorInfo> {
    let has_zero = host_monitors.iter().any(|m| m.pos_px == [0, 0]);
    host_monitors.iter().enumerate().map(|(i, m)| MonitorInfo::from_craft(m, i, has_zero)).collect()
}

/// Merge live `xrandr`/Mutter monitors with `winit`/startup monitors so hot-plugged monitors appear
/// dynamically while retaining OS DPI scales.
pub fn window_system_monitors(base_monitors: &[Monitor]) -> Vec<Monitor> {
    let live = detect_linux_monitors_cached();
    if live.is_empty() {
        return base_monitors.to_vec();
    }
    let mut merged: Vec<Monitor> = live
        .iter()
        .map(|m| {
            let scale = base_monitors
                .iter()
                .find(|b| b.key.name == m.name || (b.pos_px == [m.x, m.y] && b.size_px == [m.width, m.height]))
                .map_or(m.scale, |b| b.scale);
            Monitor::new(MonitorKey::new(m.name.clone(), [m.width, m.height]), [m.x, m.y], [m.width, m.height], scale)
        })
        .collect();
    for b in base_monitors {
        if !merged.iter().any(|m| m.key.name == b.key.name || m.pos_px == b.pos_px) {
            merged.push(b.clone());
        }
    }
    merged
}

/// Raw monitor list from `WindowHost` and OS probes, without synthetic fallback.
fn detect_monitors_raw(ctx: Option<&egui::Context>) -> Vec<MonitorInfo> {
    let host_monitors = ctx.map(|c| craft::ui::runtime::windows::WindowHost::of(c).monitors()).unwrap_or_default();
    if cfg!(test) {
        return if ctx.is_some() { convert_host_monitors(&host_monitors) } else { query_linux_monitors() };
    }
    let linux = detect_linux_monitors_cached();
    let host_converted = convert_host_monitors(&host_monitors);
    if linux.is_empty() {
        return host_converted;
    }
    let mut out = Vec::with_capacity(linux.len());
    let has_primary = linux.iter().any(|m| m.primary);
    for (i, mut m) in linux.into_iter().enumerate() {
        if !has_primary {
            m.primary = m.x == 0 && m.y == 0 || (i == 0 && out.iter().all(|x: &MonitorInfo| x.x != 0 || x.y != 0));
        }
        if let Some(hm) = host_converted.iter().find(|h| h.name == m.name || (h.x == m.x && h.y == m.y && h.width == m.width && h.height == m.height))
        {
            m.scale = hm.scale;
        }
        out.push(m);
    }
    for hm in host_converted {
        if !out.iter().any(|m| m.name == hm.name || (m.x == hm.x && m.y == hm.y)) {
            out.push(hm);
        }
    }
    out
}

/// Detect connected monitors using `ctx` (`WindowHost`) plus live OS monitor queries on desktop.
pub fn detect_monitors_ctx(ctx: Option<&egui::Context>) -> Vec<MonitorInfo> {
    let mut monitors = detect_monitors_raw(ctx);
    if monitors.is_empty() {
        monitors.push(MonitorInfo { name: "Primary".to_string(), primary: true, x: 0, y: 0, width: 1920, height: 1080, scale: 1.0 });
    }
    monitors
}

/// Detect connected monitors from live OS state (falls back to single Primary 1920×1080).
pub fn detect_monitors() -> Vec<MonitorInfo> {
    detect_monitors_ctx(None)
}

/// Whether at least two distinct non-mirrored displays exist.
/// When the host cannot count displays (`raw` empty in headless/web), returns `true` so Presenter View stays allowed.
pub fn has_second_display_ctx(ctx: &egui::Context) -> bool {
    let raw = detect_monitors_raw(Some(ctx));
    if raw.is_empty() {
        return true;
    }
    has_distinct_monitors(&raw)
}

/// Whether at least two displays exist on the host OS.
pub fn has_second_display() -> bool {
    let monitors = detect_monitors();
    has_distinct_monitors(&monitors)
}

fn has_distinct_monitors(monitors: &[MonitorInfo]) -> bool {
    if monitors.len() < 2 {
        return false;
    }
    let primary = get_primary_monitor(monitors);
    monitors.iter().any(|m| m.name != primary.name && (m.x != primary.x || m.y != primary.y))
}

pub fn get_primary_monitor(monitors: &[MonitorInfo]) -> MonitorInfo {
    monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.iter().find(|m| m.x == 0 && m.y == 0))
        .or_else(|| monitors.first())
        .cloned()
        .unwrap_or(MonitorInfo { name: "Primary".into(), primary: true, x: 0, y: 0, width: 1920, height: 1080, scale: 1.0 })
}

fn get_extended_monitor(monitors: &[MonitorInfo], primary: &MonitorInfo) -> Option<MonitorInfo> {
    monitors
        .iter()
        .find(|m| m.name != primary.name && (m.x != primary.x || m.y != primary.y))
        .or_else(|| monitors.iter().find(|m| m.name != primary.name))
        .cloned()
}

/// Parse geometry strings such as `"1920/340x1080/190+1920+0"`, `"1920x1080+-1920+0"`, or `"1920x1080-1920+0"`.
pub fn parse_geometry(geom: &str) -> Option<(u32, u32, i32, i32)> {
    let off_idx = geom.find(['+', '-'])?;
    let wh = &geom[..off_idx];
    let offset = &geom[off_idx..];

    let (x, y) = parse_xy_offset(offset)?;

    let mut wh_parts = wh.split('x');
    let w_part = wh_parts.next()?.split('/').next()?;
    let h_part = wh_parts.next()?.split('/').next()?;
    let w: u32 = w_part.parse().ok()?;
    let h: u32 = h_part.parse().ok()?;
    Some((w.max(1), h.max(1), x, y))
}

fn parse_xy_offset(offset: &str) -> Option<(i32, i32)> {
    // Handle `+-1920+0`, `+1920+-1080`, `-1920+0`, `+1920+0`.
    let s = offset.strip_prefix('+').unwrap_or(offset);
    let split = s.char_indices().skip(1).find(|(_, c)| *c == '+' || *c == '-').map(|(i, _)| i)?;
    let x_str = &s[..split];
    let y_raw = &s[split..];
    let y_str = y_raw.strip_prefix('+').unwrap_or(y_raw);
    Some((x_str.parse().ok()?, y_str.parse().ok()?))
}

/// Human-friendly display label for a monitor (e.g. `"HDMI-1: 1920×1080 (External)"`).
pub fn format_monitor_label(m: &MonitorInfo) -> String {
    let role = if m.primary { "Primary" } else { "External" };
    format!("{}: {}×{} ({role})", m.name, m.width, m.height)
}

/// Monitor options for the Slide Show ribbon and Set Up Slide Show dialog.
/// Follows PowerPoint: `Automatic`, `Primary Monitor`, and every connected external monitor by name.
pub fn monitor_choices(monitors: &[MonitorInfo], current: &str) -> Vec<(String, String)> {
    let primary = get_primary_monitor(monitors);
    let extended = get_extended_monitor(monitors, &primary);
    let auto_label = match &extended {
        Some(ext) => format!("Automatic ({})", ext.name),
        None => "Automatic (Primary)".to_string(),
    };
    let mut entries = vec![("auto".to_string(), auto_label), ("primary".to_string(), format!("Primary Monitor ({})", primary.name))];
    for m in monitors {
        if m.name != primary.name {
            entries.push((m.name.clone(), format_monitor_label(m)));
        }
    }
    if !current.is_empty() && !matches!(current, "auto" | "primary" | "extended") && !entries.iter().any(|(k, _)| k.eq_ignore_ascii_case(current)) {
        entries.push((current.to_string(), format!("{current} (Disconnected)")));
    }
    entries
}

/// Resolves which monitor gets the audience Slide Show and which gets Presenter View.
/// Returns `(audience_monitor, presenter_monitor)`.
pub fn get_active_routing_from(monitors: &[MonitorInfo], choice: &str, swapped: bool) -> (MonitorInfo, MonitorInfo) {
    let primary = get_primary_monitor(monitors);
    let extended = get_extended_monitor(monitors, &primary);

    let (mut audience_mon, mut presenter_mon) = if let Some(chosen) = monitors.iter().find(|m| m.name.eq_ignore_ascii_case(choice)) {
        let other = if chosen.name == primary.name { extended.clone().unwrap_or_else(|| primary.clone()) } else { primary.clone() };
        (chosen.clone(), other)
    } else {
        match choice {
            "primary" => (primary.clone(), extended.clone().unwrap_or_else(|| primary.clone())),
            _ => {
                // "auto" / "extended": audience goes to external monitor, presenter stays on primary (PowerPoint behavior).
                if let Some(ext) = extended { (ext, primary) } else { (primary.clone(), primary) }
            }
        }
    };

    if swapped {
        std::mem::swap(&mut audience_mon, &mut presenter_mon);
    }

    (audience_mon, presenter_mon)
}

/// Resolves active routing from live OS monitors.
pub fn get_active_routing(choice: &str, swapped: bool) -> (MonitorInfo, MonitorInfo) {
    let monitors = detect_monitors();
    get_active_routing_from(&monitors, choice, swapped)
}

/// Resolves active routing using `WindowHost` plus live OS monitors.
pub fn get_active_routing_ctx(ctx: Option<&egui::Context>, choice: &str, swapped: bool) -> (MonitorInfo, MonitorInfo) {
    let monitors = detect_monitors_ctx(ctx);
    get_active_routing_from(&monitors, choice, swapped)
}

/// Calculate audience and presenter window coordinates in logical points.
pub fn presentation_placement(choice: &str, swapped: bool) -> (egui::Pos2, egui::Pos2) {
    let (aud, pres) = get_active_routing(choice, swapped);
    (
        egui::pos2(aud.x as f32 / aud.scale.max(1.0), aud.y as f32 / aud.scale.max(1.0)),
        egui::pos2(pres.x as f32 / pres.scale.max(1.0), pres.y as f32 / pres.scale.max(1.0)),
    )
}

/// A non-fullscreen window rect strictly inside `m` (in logical points for `window_scale`), so
/// window borders never overlap an adjacent monitor before entering fullscreen or maximizing.
pub fn inset_rect_points(m: &MonitorInfo, window_scale: f32) -> egui::Rect {
    let scale = m.effective_scale(window_scale);
    let mon_w = m.width as f32 / scale;
    let mon_h = m.height as f32 / scale;
    let origin = egui::pos2(m.x as f32 / scale, m.y as f32 / scale);
    let pad_x = (mon_w * 0.08).clamp(24.0, 96.0).min(mon_w * 0.25);
    let pad_y = (mon_h * 0.08).clamp(24.0, 72.0).min(mon_h * 0.25);
    let w = (mon_w - 2.0 * pad_x).clamp(320.0, 1280.0).min(mon_w);
    let h = (mon_h - 2.0 * pad_y).clamp(240.0, 820.0).min(mon_h);
    egui::Rect::from_min_size(egui::pos2(origin.x + pad_x, origin.y + pad_y), egui::vec2(w, h))
}

/// Full usable rect for Presenter View on `m` in logical points.
pub fn presenter_rect_points(m: &MonitorInfo, window_scale: f32) -> egui::Rect {
    let scale = m.effective_scale(window_scale);
    let mon_w = m.width as f32 / scale;
    let mon_h = m.height as f32 / scale;
    let origin = egui::pos2(m.x as f32 / scale, m.y as f32 / scale);
    let margin = 24.0_f32.min(mon_w * 0.05).min(mon_h * 0.05);
    egui::Rect::from_min_size(
        egui::pos2(origin.x + margin, origin.y + margin),
        egui::vec2((mon_w - 2.0 * margin).max(640.0), (mon_h - 2.0 * margin).max(480.0)),
    )
}

/// True when the center of `outer_pt` (logical points) falls inside monitor `m`.
pub fn monitor_contains_outer(m: &MonitorInfo, outer_pt: egui::Rect, window_scale: f32) -> bool {
    let scale = m.effective_scale(window_scale);
    let cx = outer_pt.center().x * scale;
    let cy = outer_pt.center().y * scale;
    cx >= m.x as f32 && cx < (m.x as f32 + m.width as f32) && cy >= m.y as f32 && cy < (m.y as f32 + m.height as f32)
}

static ROUTING_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Bump the routing generation and return its new value.
pub fn next_routing_generation() -> u64 {
    ROUTING_GENERATION.fetch_add(1, Ordering::SeqCst) + 1
}

/// Invalidate any pending routing workers so they exit immediately without moving windows.
pub fn cancel_pending_routing() {
    ROUTING_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Move the audience window (while un-fullscreened) onto `audience_screen` via X11 `xdotool` fallback.
pub fn route_audience_x11(audience_screen: &MonitorInfo, generation: u64) {
    #[cfg(all(unix, not(target_os = "macos")))]
    if !cfg!(test) && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
        let target_x = audience_screen.x + (audience_screen.width as i32 / 10).clamp(32, 120);
        let target_y = audience_screen.y + (audience_screen.height as i32 / 10).clamp(32, 90);
        std::thread::spawn(move || {
            for attempt in 0..4 {
                if ROUTING_GENERATION.load(Ordering::SeqCst) != generation {
                    break;
                }
                let presenter_wids = get_window_ids("Presenter View");
                for wid in get_window_ids("DeckCraft") {
                    if !presenter_wids.contains(&wid) {
                        let _ =
                            std::process::Command::new("xdotool").args(["windowmove", &wid, &target_x.to_string(), &target_y.to_string()]).output();
                    }
                }
                if attempt >= 1 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        });
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = (audience_screen, generation);
}

/// Move and size Presenter View onto `presenter_screen` on Linux X11/Xwayland.
pub fn route_presenter_x11(presenter_screen: &MonitorInfo, generation: u64) {
    #[cfg(all(unix, not(target_os = "macos")))]
    if !cfg!(test) && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
        let px = presenter_screen.x + 24;
        let py = presenter_screen.y + 24;
        let pw = presenter_screen.width.saturating_sub(48).max(800);
        let ph = presenter_screen.height.saturating_sub(72).max(560);
        std::thread::spawn(move || {
            for attempt in 0..12 {
                std::thread::sleep(Duration::from_millis(60));
                if ROUTING_GENERATION.load(Ordering::SeqCst) != generation {
                    break;
                }
                let presenter_wids = get_window_ids("Presenter View");
                if !presenter_wids.is_empty() {
                    for wid in &presenter_wids {
                        let _ = std::process::Command::new("xdotool").args(["windowmove", wid, &px.to_string(), &py.to_string()]).output();
                        let _ = std::process::Command::new("xdotool").args(["windowsize", wid, &pw.to_string(), &ph.to_string()]).output();
                        let _ = std::process::Command::new("xdotool").args(["windowactivate", wid]).output();
                    }
                    if attempt >= 2 {
                        break;
                    }
                }
            }
        });
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = (presenter_screen, generation);
}

/// Restores the main DeckCraft editor window back onto its saved rect on exit.
pub fn restore_editor_x11(target_x: i32, target_y: i32) {
    cancel_pending_routing();
    #[cfg(all(unix, not(target_os = "macos")))]
    if !cfg!(test) && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let presenter_wids = get_window_ids("Presenter View");
            for wid in get_window_ids("DeckCraft") {
                if !presenter_wids.contains(&wid) {
                    let _ = std::process::Command::new("xdotool").args(["windowmove", &wid, &target_x.to_string(), &target_y.to_string()]).output();
                    let _ = std::process::Command::new("xdotool").args(["windowactivate", &wid]).output();
                }
            }
        });
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = (target_x, target_y);
}

#[cfg(all(unix, not(target_os = "macos")))]
fn get_window_ids(name_pattern: &str) -> Vec<String> {
    let pid = std::process::id().to_string();
    if let Ok(out) = std::process::Command::new("xdotool").args(["search", "--onlyvisible", "--pid", &pid, "--name", name_pattern]).output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        let wids: Vec<String> = s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        if !wids.is_empty() {
            return wids;
        }
    }
    if let Ok(out) = std::process::Command::new("xdotool").args(["search", "--onlyvisible", "--name", name_pattern]).output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        return s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_geometry() {
        assert_eq!(parse_geometry("1920/340x1080/190+0+0"), Some((1920, 1080, 0, 0)));
        assert_eq!(parse_geometry("1920/1150x1080/650+1920+0"), Some((1920, 1080, 1920, 0)));
        assert_eq!(parse_geometry("1920x1080+1920+1080"), Some((1920, 1080, 1920, 1080)));
        assert_eq!(parse_geometry("1920/340x1080/190+-1920+0"), Some((1920, 1080, -1920, 0)));
        assert_eq!(parse_geometry("1920x1080-1920-200"), Some((1920, 1080, -1920, -200)));
    }

    #[test]
    fn test_monitors_detection_fallback() {
        let monitors = detect_monitors();
        assert!(!monitors.is_empty());
        let primary = get_primary_monitor(&monitors);
        assert!(!primary.name.is_empty());
    }

    #[test]
    fn test_format_monitor_label() {
        let m = MonitorInfo { name: "HDMI-1".into(), primary: false, x: 1920, y: 0, width: 1920, height: 1080, scale: 1.0 };
        let label = format_monitor_label(&m);
        assert!(label.contains("HDMI-1"));
        assert!(label.contains("1920×1080"));
        assert!(label.contains("External"));
    }

    #[test]
    fn test_get_active_routing() {
        let (aud, pres) = get_active_routing("auto", false);
        let (swapped_aud, swapped_pres) = get_active_routing("auto", true);
        assert_eq!(aud.name, swapped_pres.name);
        assert_eq!(pres.name, swapped_aud.name);
    }

    #[test]
    fn custom_external_monitor_routes_slide_show_external_and_presenter_primary() {
        let mons = vec![
            MonitorInfo { name: "eDP-1".into(), primary: true, x: 0, y: 0, width: 1920, height: 1080, scale: 1.0 },
            MonitorInfo { name: "HDMI-1".into(), primary: false, x: 1920, y: 0, width: 1920, height: 1080, scale: 1.0 },
            MonitorInfo { name: "DP-1".into(), primary: false, x: 3840, y: 0, width: 2560, height: 1440, scale: 1.0 },
        ];

        // Default Automatic: external goes to Audience, Primary gets Presenter View.
        let (aud, pres) = get_active_routing_from(&mons, "auto", false);
        assert_eq!(aud.name, "HDMI-1");
        assert_eq!(pres.name, "eDP-1");

        // Custom external monitor DP-1: DP-1 gets Audience, Primary gets Presenter View.
        let (aud, pres) = get_active_routing_from(&mons, "DP-1", false);
        assert_eq!(aud.name, "DP-1");
        assert_eq!(pres.name, "eDP-1");

        // Primary chosen for Audience: Presenter View falls back to external HDMI-1.
        let (aud, pres) = get_active_routing_from(&mons, "primary", false);
        assert_eq!(aud.name, "eDP-1");
        assert_eq!(pres.name, "HDMI-1");

        // Swap flips Audience <-> Presenter View.
        let (aud, pres) = get_active_routing_from(&mons, "DP-1", true);
        assert_eq!(aud.name, "eDP-1");
        assert_eq!(pres.name, "DP-1");
    }

    #[test]
    fn inset_and_presenter_rects_stay_inside_target_monitor() {
        let neg_ext = MonitorInfo { name: "HDMI-1".into(), primary: false, x: -1920, y: 0, width: 1920, height: 1080, scale: 1.0 };
        let hidpi_prim = MonitorInfo { name: "eDP-1".into(), primary: true, x: 0, y: 0, width: 3840, height: 2160, scale: 2.0 };
        let inset = inset_rect_points(&neg_ext, 1.0);
        let pres = presenter_rect_points(&hidpi_prim, 2.0);
        assert!(monitor_contains_outer(&neg_ext, inset, 1.0), "inset rect must sit strictly inside negative-offset monitor");
        assert!(monitor_contains_outer(&hidpi_prim, pres, 2.0), "presenter rect must sit inside HiDPI primary monitor");

        let choices = monitor_choices(&[hidpi_prim.clone(), neg_ext.clone()], "auto");
        assert_eq!(choices[0].0, "auto");
        assert_eq!(choices[1].0, "primary");
        assert!(choices.iter().any(|(k, _)| k == "HDMI-1"));
    }
}
