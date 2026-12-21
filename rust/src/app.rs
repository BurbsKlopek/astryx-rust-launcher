use crate::airplay::{AirPlayController, AIRPLAY_AUDIO_PORT};
use crate::bridge::{self, CastEnvironmentInfo, CastPlaybackSnapshot, TvAppInfo, TvSystemStatus};
use crate::theme::{
    AppFolder, AstryxThemeId, FocusAnimStyle, IconSize, LauncherConfig, LayoutStyle,
    ScreensaverStyle, SettingsViewMode, SortOrder, StartupMode, WeatherScene, ACCENT_PRESETS,
    AIRPLAY_NAME_PRESETS, WEATHER_CITY_PRESETS,
};
use crate::updater::{self, ReleaseInfo, UpdateCheckOutcome};
use crate::weather::{self, WeatherData};
use crate::weather_fx::{self, WeatherFxParams};
use crate::web_server::{self, WebCmd, WEB_COMPANION_PORT};
use chrono::{Datelike, Local, NaiveDate, Timelike};
use egui::{
    Align, Align2, Color32, ColorImage, CornerRadius, FontId, Key, Pos2, Rect, RichText,
    ScrollArea, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PREF_CONFIG_KEY: &str = "astryx_rust_config_v1";
const DONATE_URL: &str = "https://buymeacoffee.com/burbsklopek";

struct FlagGuard(Arc<AtomicBool>);

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn sanitize_line(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max_chars).collect()
}

enum BgMsg {
    AppsLoaded(Vec<TvAppInfo>),
    IconDone(u64, String, Option<ColorImage>),
    StatusLoaded(TvSystemStatus, bool, bool), // (status, is_home, is_music_active)
    WeatherLoaded(WeatherData),
    CityGeocoded(String, f64, f64),
    WallpaperDone(u64, WeatherScene, u8, Option<String>, Option<ColorImage>),
    RamCleared(i32, i32), // (before_mb, after_mb)
    UpdateChecked(UpdateCheckOutcome, bool), // (outcome, silent)
    UpdateDownloadProgress(u64, u64),
    UpdateDownloadDone(Result<String, String>),
    CastEnvLoaded(CastEnvironmentInfo),
    CastPlaybackLoaded(CastPlaybackSnapshot),
}

#[derive(Debug, Clone)]
enum UpdaterState {
    Idle,
    Checking,
    UpToDate { latest: Option<String> },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: u64,
    },
    ReadyToInstall {
        release: ReleaseInfo,
        apk_path: String,
    },
    NeedPermission {
        release: ReleaseInfo,
        apk_path: String,
    },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FocusTarget {
    Dock(usize), // 0:Wifi, 1:Vpn, 2:Search, [8:Cast], 3:Theme, 5:Refresh, 6:Settings
    Weather,
    Fav(usize),
    App(usize),
    RamPill,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveModal {
    None,
    Welcome,
    Weather,
    Theme,
    Settings,
    Updater,
    Overlay,
    Donate,
    WeatherCity,
    Folders,
    PowerMenu,
    PhoneCompanion,
    Backup,
    StartupOptions,
    Search,
    AppContext(String), // package_name
    RenameApp(String),  // package_name
    SettingsQuickMenu,
    CastHub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsZone {
    Ribbon,   // Top Cinema Ribbon: 0..4 category tabs, 4 = Close button
    List,     // Left 60% settings list
    QuickBar, // Bottom-right Android TV shortcuts (0..4) & Boost RAM (4)
}

pub struct AstryxTvApp {
    config: LauncherConfig,
    apps: Vec<TvAppInfo>,
    cached_visible: Arc<Vec<TvAppInfo>>,
    cached_favs: Arc<Vec<TvAppInfo>>,
    cached_sec: u32,
    cached_time_str: String,
    cached_date_str: String,
    cached_date_short: String,
    status: TvSystemStatus,
    is_default_home: bool,
    is_music_active: bool,
    local_ip: String,
    weather: Option<WeatherData>,
    use_fahrenheit: bool,

    // Textures
    icon_textures: HashMap<String, TextureHandle>,
    icon_loading: HashSet<String>,
    icon_cache_gen: u64,
    wallpaper_tex: Option<(WeatherScene, u8, TextureHandle)>,
    wallpaper_loading: Option<(WeatherScene, u8)>,
    wallpaper_in_flight: bool,
    wallpaper_gen: u64,
    pending_wallpaper_reload: bool,
    pending_custom_wallpaper: Option<String>,
    shader_wallpapers: Arc<Mutex<crate::shader_wallpapers::ShaderWallpaperRenderer>>,
    was_paused: bool,

    // AirPlay, Phone Companion & Google Cast
    airplay: AirPlayController,
    web_companion: web_server::WebCompanionController,
    cast_env: CastEnvironmentInfo,
    cast_playback: CastPlaybackSnapshot,

    // Internal OTA Updater
    app_version: String,
    display_hz: f32,
    max_display_hz: f32,
    vrr_supported: bool,
    frame_time_ms_ema: f32,
    cpu_time_ms_ema: f32,
    last_frame_start: Instant,
    last_frame_was_paced_anim: bool,
    adaptive_bg_fps: f32,
    adaptive_bg_tier: u8,
    last_tier_change_at: Instant,
    last_vrr_vote_hz: f32,
    last_vrr_vote_at: Instant,
    last_hz_poll: Instant,
    fps_frame_count: u32,
    fps_window_start: Instant,
    fps_current: f32,
    fps_overlay_active: bool,
    updater_state: UpdaterState,

    // Navigation & Modals
    focus: FocusTarget,
    last_app_idx: usize,
    focus_changed: bool,
    focus_changed_at: Instant,
    dock_pill_pos: f32,
    dock_pill_vel: f32,
    dock_pill_last: Instant,
    modal: ActiveModal,
    modal_stack: Vec<(ActiveModal, usize)>,
    modal_focus: usize,
    modal_close_focused: bool,
    modal_just_opened: bool,
    modal_wait_key_release: bool,
    modal_focus_changed: bool,
    modal_opened_at: Instant,
    last_back_handled: Instant,
    last_sat_refresh: Instant,
    settings_tab: usize,
    settings_zone: SettingsZone,
    settings_ribbon_focus: usize,
    settings_sys_col: usize,
    select_down_since: Option<Instant>,
    select_long_triggered: bool,
    search_query: String,
    rename_input: String,
    toast: Option<(String, Instant)>,

    // Async messaging & timers
    tx: Sender<BgMsg>,
    rx: Receiver<BgMsg>,
    web_tx: SyncSender<WebCmd>,
    web_rx: Receiver<WebCmd>,
    config_snapshot: Arc<Mutex<String>>,
    loading_apps: Arc<AtomicBool>,
    loading_status: Arc<AtomicBool>,
    loading_cast_env: Arc<AtomicBool>,
    clearing_ram: Arc<AtomicBool>,
    loading_weather: Arc<AtomicBool>,
    geocoding_city: Arc<AtomicBool>,
    last_input_at: Instant,
    ambient_active: bool,
    active_folder_idx: Option<usize>,
    startup_pending: bool,
    startup_started_at: Instant,
    start_time: Instant,
    last_status_poll: Instant,
    last_weather_poll: Instant,
    last_grid_cols: usize,
    pending_apps_refresh: bool,
}

impl AstryxTvApp {
    fn install_crisp_tv_fonts(ctx: &egui::Context) {
        let candidates = [
            "/system/fonts/Google_Sans-500-100_0-0_0.ttf",
            "/system/fonts/DroidSans-Bold.ttf",
            "/system/fonts/RobotoStatic-Regular.ttf",
        ];
        for path in candidates {
            if let Ok(bytes) = std::fs::read(path) {
                let mut fonts = egui::FontDefinitions::default();
                fonts.font_data.insert(
                    "tv_sans".to_owned(),
                    std::sync::Arc::new(egui::FontData::from_owned(bytes)),
                );
                if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                    fam.insert(0, "tv_sans".to_owned());
                }
                ctx.set_fonts(fonts);
                log::info!("Loaded crisp Android TV system font: {path}");
                break;
            }
        }
    }

    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        bridge::set_egui_ctx(cc.egui_ctx.clone());
        Self::install_crisp_tv_fonts(&cc.egui_ctx);

        // Smooth 4K vector tessellation (0.1 tolerance = ultra-crisp icons and curves at 4K)
        cc.egui_ctx.options_mut(|o| {
            o.tessellation_options.feathering = true;
            o.tessellation_options.feathering_size_in_pixels = 1.0;
            o.tessellation_options.bezier_tolerance = 0.1;
            o.tessellation_options.round_text_to_pixels = true;
        });

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::TRANSPARENT;
        visuals.window_fill = Color32::from_rgba_unmultiplied(14, 16, 28, 220);
        cc.egui_ctx.set_visuals(visuals);

        // Load saved config
        let cache_dir = bridge::get_cache_dir();
        let saved = bridge::get_pref(PREF_CONFIG_KEY);
        let mut config: LauncherConfig = if !saved.is_empty() {
            serde_json::from_str(&saved).unwrap_or_default()
        } else {
            LauncherConfig::default()
        };
        config.sanitize(&cache_dir, &[]);

        let (tx, rx) = mpsc::channel();
        let (web_tx, web_rx) = mpsc::sync_channel(64);
        let now = Instant::now();
        let config_json =
            serde_json::to_string_pretty(&config.sanitized_for_export()).unwrap_or_else(|_| "{}".to_string());
        let config_snapshot = Arc::new(Mutex::new(config_json));
        let local_ip = bridge::get_local_ip();
        let web_enabled = config.web_companion_enabled;
        let show_welcome = !config.onboarding_done;
        let startup_pending = config.onboarding_done && config.startup_mode != StartupMode::Home;
        if config.lightweight_mode {
            cc.egui_ctx.options_mut(|o| {
                o.tessellation_options.bezier_tolerance = 0.6;
            });
        }
        bridge::set_vrr_enabled(config.allow_vrr);
        let display_hz = bridge::get_refresh_rate();
        let max_display_hz = bridge::get_max_refresh_rate().max(display_hz);
        let vrr_supported = bridge::is_vrr_supported();

        let mut app = Self {
            config,
            apps: Vec::new(),
            cached_visible: Arc::new(Vec::new()),
            cached_favs: Arc::new(Vec::new()),
            cached_sec: u32::MAX,
            cached_time_str: String::new(),
            cached_date_str: String::new(),
            cached_date_short: String::new(),
            status: TvSystemStatus::default(),
            is_default_home: false,
            is_music_active: false,
            local_ip: local_ip.clone(),
            weather: None,
            use_fahrenheit: false,
            icon_textures: HashMap::new(),
            icon_loading: HashSet::new(),
            icon_cache_gen: 1,
            wallpaper_tex: None,
            wallpaper_loading: None,
            wallpaper_in_flight: false,
            wallpaper_gen: 1,
            pending_wallpaper_reload: false,
            pending_custom_wallpaper: None,
            shader_wallpapers: Arc::new(Mutex::new(
                crate::shader_wallpapers::ShaderWallpaperRenderer::new(),
            )),
            was_paused: false,
            airplay: AirPlayController::new(),
            web_companion: web_server::WebCompanionController::new(),
            cast_env: CastEnvironmentInfo::default(),
            cast_playback: CastPlaybackSnapshot::default(),
            app_version: bridge::get_app_version(),
            display_hz,
            max_display_hz,
            vrr_supported,
            frame_time_ms_ema: 1000.0 / display_hz.max(60.0),
            cpu_time_ms_ema: 4.0,
            last_frame_start: now,
            last_frame_was_paced_anim: false,
            adaptive_bg_fps: 60.0_f32.min(max_display_hz),
            adaptive_bg_tier: 0,
            last_tier_change_at: now - Duration::from_secs(5),
            last_vrr_vote_hz: -1.0,
            last_vrr_vote_at: now - Duration::from_secs(5),
            last_hz_poll: now,
            fps_frame_count: 0,
            fps_window_start: now,
            fps_current: display_hz,
            fps_overlay_active: false,
            updater_state: UpdaterState::Idle,
            focus: FocusTarget::App(0),
            last_app_idx: 0,
            focus_changed: false,
            focus_changed_at: now - Duration::from_secs(2),
            dock_pill_pos: 0.0,
            dock_pill_vel: 0.0,
            dock_pill_last: now,
            modal: if show_welcome {
                ActiveModal::Welcome
            } else {
                ActiveModal::None
            },
            modal_stack: Vec::new(),
            modal_focus: if show_welcome { 4 } else { 0 },
            modal_close_focused: false,
            modal_just_opened: false,
            modal_wait_key_release: false,
            modal_focus_changed: false,
            modal_opened_at: now,
            last_back_handled: now - Duration::from_secs(2),
            last_sat_refresh: now,
            settings_tab: 0,
            settings_zone: SettingsZone::List,
            settings_ribbon_focus: 0,
            settings_sys_col: 0,
            select_down_since: None,
            select_long_triggered: false,
            search_query: String::new(),
            rename_input: String::new(),
            toast: None,
            tx,
            rx,
            web_tx: web_tx.clone(),
            web_rx,
            config_snapshot: config_snapshot.clone(),
            loading_apps: Arc::new(AtomicBool::new(false)),
            loading_status: Arc::new(AtomicBool::new(false)),
            loading_cast_env: Arc::new(AtomicBool::new(false)),
            clearing_ram: Arc::new(AtomicBool::new(false)),
            loading_weather: Arc::new(AtomicBool::new(false)),
            geocoding_city: Arc::new(AtomicBool::new(false)),
            last_input_at: now,
            ambient_active: false,
            active_folder_idx: None,
            startup_pending,
            startup_started_at: now,
            start_time: now,
            last_status_poll: now - Duration::from_secs(60),
            last_weather_poll: now - Duration::from_secs(900),
            last_grid_cols: 6,
            pending_apps_refresh: false,
        };

        if web_enabled {
            app.web_companion.start(
                web_tx,
                cc.egui_ctx.clone(),
                cache_dir.clone(),
                config_snapshot,
                &local_ip,
            );
        }
        if app.config.airplay_enabled {
            app.airplay.start(
                &app.config.airplay_name,
                cache_dir,
                cc.egui_ctx.clone(),
                app.config.airplay_video_enabled,
                local_ip,
            );
        }
        bridge::refresh_google_cast_discovery();
        app.spawn_refresh_cast_env(cc.egui_ctx.clone());
        if app.config.auto_clear_ram_on_home {
            app.spawn_clear_ram(cc.egui_ctx.clone());
        }

        app.spawn_load_apps(cc.egui_ctx.clone());
        app.spawn_load_status(cc.egui_ctx.clone());
        app.spawn_load_weather(cc.egui_ctx.clone());
        app.ensure_wallpaper(cc.egui_ctx.clone());
        app.spawn_check_update(cc.egui_ctx.clone(), true);
        if app.config.show_fps_meter {
            app.fps_overlay_active =
                bridge::set_fps_overlay(true, app.config.overlay_flags()) == "ON";
        }
        app
    }

    fn save_config(&mut self) {
        self.rebuild_app_lists();
        if let Ok(json) = serde_json::to_string(&self.config) {
            bridge::set_pref(PREF_CONFIG_KEY, &json);
        }
        if let Ok(pretty) = serde_json::to_string_pretty(&self.config.sanitized_for_export()) {
            if let Ok(mut g) = self.config_snapshot.lock() {
                *g = pretty;
            }
        }
    }

    fn update_clock_cache(&mut self) {
        let now = Local::now();
        let sec = now.second();
        if sec != self.cached_sec || self.cached_time_str.is_empty() {
            self.cached_sec = sec;
            self.cached_time_str = if self.config.clock_24h {
                now.format("%H:%M:%S").to_string()
            } else {
                now.format("%I:%M:%S %p").to_string()
            };
            self.cached_date_str = format!("{}  •  {}", now.format("%A, %d %B %Y"), self.config.weather_city);
            self.cached_date_short = now.format("%a %d %b").to_string();
        }
    }

    fn rebuild_app_lists(&mut self) {
        let vis = self.visible_apps();
        let favs = self.favorite_apps(&vis);
        self.cached_visible = Arc::new(vis);
        self.cached_favs = Arc::new(favs);
        // Reset clock cache in case 24h toggle changed
        self.cached_sec = u32::MAX;
        // Clamp focus safely if apps/favorites shrank
        match self.focus {
            FocusTarget::Fav(i) => {
                if self.cached_favs.is_empty() {
                    self.focus = if !self.cached_visible.is_empty() {
                        FocusTarget::App(0)
                    } else {
                        FocusTarget::Dock(self.settings_dock_pos())
                    };
                } else if i >= self.cached_favs.len() {
                    self.focus = FocusTarget::Fav(self.cached_favs.len() - 1);
                }
            }
            FocusTarget::App(i) => {
                if self.cached_visible.is_empty() {
                    self.focus = FocusTarget::Dock(self.settings_dock_pos());
                } else if i >= self.cached_visible.len() {
                    self.focus = FocusTarget::App(self.cached_visible.len() - 1);
                }
            }
            _ => {}
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn open_modal(&mut self, modal: ActiveModal) {
        if matches!(modal, ActiveModal::PhoneCompanion | ActiveModal::CastHub) {
            self.local_ip = bridge::get_local_ip();
            self.web_companion.set_local_ip(&self.local_ip);
        }
        if modal == ActiveModal::Settings && self.modal == ActiveModal::None {
            self.settings_tab = 0;
            self.settings_zone = SettingsZone::List;
            self.settings_ribbon_focus = 0;
        }
        if modal == ActiveModal::None {
            self.modal_stack.clear();
        } else if self.modal != ActiveModal::None && self.modal != modal {
            self.modal_stack.push((self.modal.clone(), self.modal_focus));
        }
        self.modal = modal;
        self.modal_focus = 0;
        self.modal_close_focused = false;
        self.modal_just_opened = true;
        self.modal_wait_key_release = true;
        self.modal_focus_changed = true;
        self.modal_opened_at = Instant::now();
        self.select_down_since = None;
        self.select_long_triggered = false;
    }

    fn close_modal_step(&mut self) {
        if self.modal == ActiveModal::Welcome {
            self.config.onboarding_done = true;
            self.save_config();
        }
        self.modal_close_focused = false;
        if let Some((prev_modal, prev_focus)) = self.modal_stack.pop() {
            if prev_modal == ActiveModal::Settings {
                self.settings_zone = SettingsZone::List;
            }
            self.modal = prev_modal;
            self.modal_focus = prev_focus;
            self.modal_just_opened = true;
            self.modal_wait_key_release = true;
            self.modal_focus_changed = true;
            self.modal_opened_at = Instant::now();
        } else {
            self.modal = ActiveModal::None;
        }
    }

    fn display_label(&self, app: &TvAppInfo) -> String {
        self.config
            .custom_labels
            .get(&app.package_name)
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| app.label.clone())
    }

    fn active_scene(&self) -> WeatherScene {
        if self.config.weather_scene != WeatherScene::Auto {
            return self.config.weather_scene;
        }
        if let Some(w) = &self.weather {
            w.scene
        } else {
            let h = Local::now().format("%H").to_string().parse::<u32>().unwrap_or(12);
            if (6..=7).contains(&h) || (16..=18).contains(&h) {
                WeatherScene::Golden
            } else if (8..=15).contains(&h) {
                WeatherScene::ClearDay
            } else {
                WeatherScene::ClearNight
            }
        }
    }

    fn companion_url(&self, fragment: &str) -> String {
        let tok = self.web_companion.token();
        let mut url = format!("http://{}:{WEB_COMPANION_PORT}/", self.local_ip);
        let clean_frag = fragment.trim().trim_start_matches('#');
        if !tok.is_empty() {
            url.push_str("#token=");
            url.push_str(&tok);
            if !clean_frag.is_empty() {
                url.push('&');
                url.push_str(clean_frag);
            }
        } else if !clean_frag.is_empty() {
            url.push('#');
            url.push_str(clean_frag);
        }
        url
    }

    fn invalidate_wallpaper(&mut self) {
        self.wallpaper_gen = self.wallpaper_gen.wrapping_add(1);
        self.wallpaper_tex = None;
        self.wallpaper_loading = None;
        self.pending_wallpaper_reload = true;
    }

    fn apply_restored_config(&mut self, mut cfg: LauncherConfig, ctx: &egui::Context) {
        cfg.airplay_video_enabled = self.config.airplay_video_enabled;
        let cache_dir = bridge::get_cache_dir();
        cfg.sanitize(&cache_dir, &self.apps);
        self.config = cfg;
        self.pending_custom_wallpaper = None;
        self.save_config();
        let tol = if self.config.lightweight_mode { 0.6 } else { 0.1 };
        ctx.options_mut(|o| {
            o.tessellation_options.bezier_tolerance = tol;
        });
        self.icon_textures.clear();
        self.icon_loading.clear();
        bridge::set_vrr_enabled(self.config.allow_vrr);
        self.adaptive_bg_tier = 0;
        self.last_vrr_vote_hz = -1.0;
        self.display_hz = bridge::get_refresh_rate();
        self.max_display_hz = bridge::get_max_refresh_rate().max(self.display_hz);
        self.vrr_supported = bridge::is_vrr_supported();
        let ov_res = bridge::set_fps_overlay(self.config.show_fps_meter, self.config.overlay_flags());
        self.fps_overlay_active = ov_res == "ON";
        self.spawn_load_weather(ctx.clone());
        self.invalidate_wallpaper();
        self.ensure_wallpaper(ctx.clone());
        if self.config.airplay_enabled {
            self.airplay.start(
                &self.config.airplay_name,
                cache_dir.clone(),
                ctx.clone(),
                self.config.airplay_video_enabled,
                self.local_ip.clone(),
            );
        } else {
            self.airplay.stop();
        }
        if self.config.web_companion_enabled {
            self.web_companion.start(
                self.web_tx.clone(),
                ctx.clone(),
                cache_dir,
                self.config_snapshot.clone(),
                &self.local_ip,
            );
        } else {
            self.web_companion.stop();
        }
    }

    fn force_refresh_all(&mut self, ctx: &egui::Context) {
        self.invalidate_icon_cache();
        self.spawn_load_apps(ctx.clone());
        self.spawn_load_status(ctx.clone());
        self.spawn_load_weather(ctx.clone());
        let sc = self.active_scene();
        if matches!(sc, WeatherScene::LiveUkSat | WeatherScene::LiveEarth) {
            self.last_sat_refresh = Instant::now();
            self.invalidate_wallpaper();
            self.ensure_wallpaper(ctx.clone());
        }
        self.show_toast("Refreshed apps, weather & live wallpaper");
    }

    fn spawn_load_apps(&self, ctx: egui::Context) {
        if self
            .loading_apps
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard_flag = self.loading_apps.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _guard = FlagGuard(guard_flag);
            let apps = bridge::get_installed_apps();
            let _ = tx.send(BgMsg::AppsLoaded(apps));
            ctx.request_repaint();
        });
    }

    fn spawn_load_status(&mut self, ctx: egui::Context) {
        self.last_status_poll = Instant::now();
        if self
            .loading_status
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard_flag = self.loading_status.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _guard = FlagGuard(guard_flag);
            let status = bridge::get_system_status();
            let is_home = bridge::is_default_home();
            let music = bridge::is_music_active();
            let cast_env = bridge::get_cast_environment();
            let cast_pb = bridge::get_cast_playback();
            let _ = tx.send(BgMsg::StatusLoaded(status, is_home, music));
            let _ = tx.send(BgMsg::CastEnvLoaded(cast_env));
            let _ = tx.send(BgMsg::CastPlaybackLoaded(cast_pb));
            ctx.request_repaint();
        });
    }

    fn spawn_refresh_cast_env(&self, ctx: egui::Context) {
        if self
            .loading_cast_env
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard_flag = self.loading_cast_env.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _guard = FlagGuard(guard_flag);
            let env = bridge::get_cast_environment();
            let pb = bridge::get_cast_playback();
            let _ = tx.send(BgMsg::CastEnvLoaded(env));
            let _ = tx.send(BgMsg::CastPlaybackLoaded(pb));
            ctx.request_repaint();
        });
    }

    fn spawn_clear_ram(&mut self, ctx: egui::Context) {
        if self
            .clearing_ram
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard_flag = self.clearing_ram.clone();
        let before = self.status.ram_free_mb;
        let tx = self.tx.clone();
        self.show_toast("Clearing background RAM...");
        std::thread::spawn(move || {
            let _guard = FlagGuard(guard_flag);
            let after = bridge::clear_ram();
            let _ = tx.send(BgMsg::RamCleared(before, after));
            ctx.request_repaint();
        });
    }

    fn has_update_available(&self) -> bool {
        matches!(
            self.updater_state,
            UpdaterState::Available(_)
                | UpdaterState::Downloading { .. }
                | UpdaterState::ReadyToInstall { .. }
                | UpdaterState::NeedPermission { .. }
        )
    }

    fn spawn_check_update(&mut self, ctx: egui::Context, silent: bool) {
        if matches!(
            self.updater_state,
            UpdaterState::Checking | UpdaterState::Downloading { .. }
        ) {
            return;
        }
        if !silent {
            self.updater_state = UpdaterState::Checking;
        }
        let current = self.app_version.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let outcome = updater::check_for_update(&current);
            let _ = tx.send(BgMsg::UpdateChecked(outcome, silent));
            ctx.request_repaint();
        });
    }

    fn spawn_download_update(&mut self, ctx: egui::Context, release: ReleaseInfo) {
        if matches!(self.updater_state, UpdaterState::Downloading { .. }) {
            return;
        }
        let url = release.apk_url.clone();
        let expected_size = release.apk_size;
        let expected_sha256 = release.apk_sha256.clone();
        self.updater_state = UpdaterState::Downloading {
            release,
            downloaded: 0,
            total: expected_size,
        };
        let cache_dir = bridge::get_cache_dir();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let ctx_prog = ctx.clone();
            let res = updater::download_apk(
                &url,
                &cache_dir,
                expected_size,
                expected_sha256.as_deref(),
                move |dl, tot| {
                    let _ = tx_prog.send(BgMsg::UpdateDownloadProgress(dl, tot));
                    ctx_prog.request_repaint();
                },
            );
            let _ = tx.send(BgMsg::UpdateDownloadDone(res));
            ctx.request_repaint();
        });
    }

    fn trigger_install_apk(&mut self, release: ReleaseInfo, apk_path: String) {
        let res = bridge::install_apk(&apk_path);
        if res == "OK" {
            self.updater_state = UpdaterState::ReadyToInstall { release, apk_path };
            self.show_toast("Launching Android TV installer...");
        } else if res == "NEED_PERMISSION" {
            self.updater_state = UpdaterState::NeedPermission { release, apk_path };
            self.show_toast("Enable 'Install unknown apps' for Manticore, then press Install");
        } else {
            let msg = res.strip_prefix("ERR:").unwrap_or(&res).to_string();
            self.updater_state = UpdaterState::Error(msg.clone());
            self.show_toast(format!("Install error: {msg}"));
        }
    }

    fn spawn_load_weather(&mut self, ctx: egui::Context) {
        self.last_weather_poll = Instant::now();
        if self
            .loading_weather
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard_flag = self.loading_weather.clone();
        let lat = self.config.weather_lat;
        let lon = self.config.weather_lon;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _guard = FlagGuard(guard_flag);
            if let Some(w) = weather::fetch_weather_for(lat, lon) {
                let _ = tx.send(BgMsg::WeatherLoaded(w));
                ctx.request_repaint();
            }
        });
    }

    fn ensure_wallpaper(&mut self, ctx: egui::Context) {
        let scene = if self.pending_custom_wallpaper.is_some() {
            WeatherScene::CustomLocal
        } else {
            self.active_scene()
        };
        if scene.is_procedural_shader() {
            self.wallpaper_tex = None;
            self.wallpaper_loading = None;
            self.pending_wallpaper_reload = false;
            return;
        }
        let blur = self.config.bg_blur;
        if self.pending_custom_wallpaper.is_none() {
            if let Some((loaded_scene, loaded_blur, _)) = &self.wallpaper_tex {
                if *loaded_scene == scene && *loaded_blur == blur {
                    return;
                }
            }
        }
        if self.wallpaper_in_flight {
            self.pending_wallpaper_reload = true;
            return;
        }
        if self.wallpaper_loading == Some((scene, blur)) && self.pending_custom_wallpaper.is_none() {
            return;
        }
        self.wallpaper_in_flight = true;
        self.pending_wallpaper_reload = false;
        self.wallpaper_loading = Some((scene, blur));
        let gen = self.wallpaper_gen;
        let custom_commit = self.pending_custom_wallpaper.clone();
        let custom_path = custom_commit
            .clone()
            .unwrap_or_else(|| self.config.custom_wallpaper_path.clone());
        let cache_dir = bridge::get_cache_dir();
        let lightweight = self.config.lightweight_mode;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let img = weather::fetch_wallpaper_image(
                scene,
                blur,
                &custom_path,
                &cache_dir,
                lightweight,
            );
            let _ = tx.send(BgMsg::WallpaperDone(gen, scene, blur, custom_commit, img));
            ctx.request_repaint();
        });
    }

    fn icon_pixel_size(&self) -> usize {
        if self.config.lightweight_mode {
            112
        } else {
            144
        }
    }

    fn invalidate_icon_cache(&mut self) {
        self.icon_cache_gen = self.icon_cache_gen.wrapping_add(1);
        self.icon_textures.clear();
        self.icon_loading.clear();
    }

    fn trim_memory_caches(&mut self, level: i32) {
        // TRIM_MEMORY_UI_HIDDEN (20) / severe running trim (10/15) / background (40+)
        if level >= 20 || level == 10 || level == 15 {
            self.wallpaper_tex = None;
            self.wallpaper_loading = None;
        }
        if level >= 40 || level == 10 || level == 15 {
            self.invalidate_icon_cache();
        } else if level >= 20 && self.icon_textures.len() > 10 {
            let keep: HashSet<&str> = self
                .cached_visible
                .iter()
                .take(10)
                .map(|a| a.package_name.as_str())
                .collect();
            self.icon_textures.retain(|k, _| keep.contains(k.as_str()));
        }
    }

    fn icon_texture_options() -> TextureOptions {
        TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::ClampToEdge,
            mipmap_mode: Some(egui::TextureFilter::Linear),
        }
    }

    fn request_icon(&mut self, pkg: &str, ctx: &egui::Context) {
        if self.icon_textures.contains_key(pkg) || self.icon_loading.contains(pkg) {
            return;
        }
        self.icon_loading.insert(pkg.to_string());
        let tx = self.tx.clone();
        let pkg_owned = pkg.to_string();
        let ctx_clone = ctx.clone();
        let icon_px = self.icon_pixel_size();
        let gen = self.icon_cache_gen;
        std::thread::spawn(move || {
            let img = bridge::get_app_icon_circular(&pkg_owned, icon_px);
            let _ = tx.send(BgMsg::IconDone(gen, pkg_owned, img));
            ctx_clone.request_repaint();
        });
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BgMsg::AppsLoaded(apps) => {
                    let prev_times: HashMap<String, u64> = self
                        .apps
                        .iter()
                        .map(|a| (a.package_name.clone(), a.last_update_time))
                        .collect();
                    let new_times: HashMap<&str, u64> = apps
                        .iter()
                        .map(|a| (a.package_name.as_str(), a.last_update_time))
                        .collect();
                    let keep_cached = |k: &String| match new_times.get(k.as_str()) {
                        None => false,
                        Some(&new_ts) => match prev_times.get(k.as_str()) {
                            Some(&old_ts) => old_ts == new_ts,
                            None => true,
                        },
                    };
                    self.icon_textures.retain(|k, _| keep_cached(k));
                    self.icon_loading.retain(keep_cached);
                    self.apps = apps;
                    if !self.apps.is_empty()
                        && !self.config.startup_app_pkg.is_empty()
                        && !self
                            .apps
                            .iter()
                            .any(|a| a.package_name == self.config.startup_app_pkg)
                    {
                        self.config.startup_app_pkg.clear();
                        if self.config.startup_mode == StartupMode::LaunchApp {
                            self.config.startup_mode = StartupMode::Home;
                        }
                        self.save_config();
                    }
                    self.rebuild_app_lists();
                    if matches!(self.focus, FocusTarget::App(0)) && self.cached_visible.is_empty() {
                        self.focus = FocusTarget::Dock(self.settings_dock_pos());
                    }
                    // Lazy-load only the initial visible slice (first 16 visible + 12 favorites) on 1 worker thread
                    let mut seen_init = HashSet::new();
                    let mut pkgs: Vec<String> = Vec::new();
                    for a in self.cached_favs.iter().take(12).chain(self.cached_visible.iter().take(16)) {
                        if !self.icon_textures.contains_key(&a.package_name)
                            && !self.icon_loading.contains(&a.package_name)
                            && seen_init.insert(a.package_name.clone())
                        {
                            pkgs.push(a.package_name.clone());
                        }
                    }
                    for p in &pkgs {
                        self.icon_loading.insert(p.clone());
                    }
                    if !pkgs.is_empty() {
                        let tx = self.tx.clone();
                        let ctx_c = ctx.clone();
                        let icon_px = self.icon_pixel_size();
                        let gen = self.icon_cache_gen;
                        std::thread::spawn(move || {
                            for pkg in pkgs {
                                let img = bridge::get_app_icon_circular(&pkg, icon_px);
                                let _ = tx.send(BgMsg::IconDone(gen, pkg, img));
                                ctx_c.request_repaint();
                            }
                        });
                    }
                }
                BgMsg::IconDone(gen, pkg, img) => {
                    if gen != self.icon_cache_gen {
                        continue;
                    }
                    self.icon_loading.remove(&pkg);
                    if let Some(img) = img {
                        const MAX_ICON_CACHE: usize = 48;
                        if self.icon_textures.len() >= MAX_ICON_CACHE
                            && !self.icon_textures.contains_key(&pkg)
                        {
                            let keep: HashSet<&str> = self
                                .cached_favs
                                .iter()
                                .take(12)
                                .chain(self.cached_visible.iter().take(16))
                                .map(|a| a.package_name.as_str())
                                .collect();
                            let evict_key = self
                                .icon_textures
                                .keys()
                                .find(|k| !keep.contains(k.as_str()))
                                .or_else(|| self.icon_textures.keys().next())
                                .cloned();
                            if let Some(k) = evict_key {
                                self.icon_textures.remove(&k);
                            }
                        }
                        let tex = ctx.load_texture(
                            format!("icon_{pkg}"),
                            img,
                            Self::icon_texture_options(),
                        );
                        self.icon_textures.insert(pkg, tex);
                    }
                }
                BgMsg::StatusLoaded(st, is_home, music) => {
                    self.status = st;
                    self.is_default_home = is_home;
                    self.is_music_active = music;
                }
                BgMsg::WeatherLoaded(w) => {
                    self.weather = Some(w);
                    self.ensure_wallpaper(ctx.clone());
                }
                BgMsg::CityGeocoded(label, lat, lon) => {
                    self.config.weather_city = label.clone();
                    self.config.weather_lat = lat;
                    self.config.weather_lon = lon;
                    self.save_config();
                    self.spawn_load_weather(ctx.clone());
                    self.show_toast(format!("Weather set to {label}"));
                }
                BgMsg::WallpaperDone(gen, scene, blur, custom_commit, img) => {
                    self.wallpaper_in_flight = false;
                    if self.wallpaper_loading == Some((scene, blur)) {
                        self.wallpaper_loading = None;
                    }
                    let is_current = gen == self.wallpaper_gen;
                    if let Some(custom_path) = custom_commit {
                        if self.pending_custom_wallpaper.as_deref() == Some(custom_path.as_str()) {
                            self.pending_custom_wallpaper = None;
                        }
                        if is_current {
                            if let Some(img) = img {
                                self.config.custom_wallpaper_path = custom_path;
                                self.config.weather_scene = WeatherScene::CustomLocal;
                                self.save_config();
                                let tex = ctx.load_texture(
                                    format!("wp_{scene:?}_{blur}"),
                                    img,
                                    TextureOptions::LINEAR,
                                );
                                self.wallpaper_tex = Some((scene, blur, tex));
                                self.show_toast("Applied custom 4K wallpaper!");
                            } else {
                                let _ = std::fs::remove_file(&custom_path);
                                self.show_toast("Wallpaper image invalid or unreadable");
                            }
                        }
                    } else if is_current && scene == self.active_scene() {
                        if let Some(img) = img {
                            let tex = ctx.load_texture(
                                format!("wp_{scene:?}_{blur}"),
                                img,
                                TextureOptions::LINEAR,
                            );
                            self.wallpaper_tex = Some((scene, blur, tex));
                        }
                    }
                    if self.pending_wallpaper_reload {
                        self.pending_wallpaper_reload = false;
                        self.ensure_wallpaper(ctx.clone());
                    }
                }
                BgMsg::RamCleared(before, after) => {
                    if after > 0 {
                        self.status.ram_free_mb = after;
                        let freed = (after - before).max(0);
                        if freed > 0 {
                            self.show_toast(format!("✓ RAM Cleared — +{freed} MB freed ({after} MB free)"));
                        } else {
                            self.show_toast(format!("✓ RAM Optimized — {after} MB free"));
                        }
                    } else {
                        self.show_toast("✓ RAM Optimized");
                    }
                }
                BgMsg::UpdateChecked(outcome, silent) => match outcome {
                    UpdateCheckOutcome::Available(rel) => {
                        let tag = rel.tag.clone();
                        self.updater_state = UpdaterState::Available(rel);
                        if silent {
                            self.show_toast(format!("Update {tag} available — open Settings → App Updates"));
                        }
                    }
                    UpdateCheckOutcome::UpToDate { latest, .. } => {
                        if !silent || !self.has_update_available() {
                            self.updater_state = UpdaterState::UpToDate { latest };
                        }
                    }
                    UpdateCheckOutcome::Error(err) => {
                        if !silent {
                            self.updater_state = UpdaterState::Error(err);
                        }
                    }
                },
                BgMsg::UpdateDownloadProgress(dl, tot) => {
                    if let UpdaterState::Downloading {
                        downloaded, total, ..
                    } = &mut self.updater_state
                    {
                        *downloaded = dl;
                        *total = tot;
                    }
                }
                BgMsg::UpdateDownloadDone(res) => match res {
                    Ok(path) => {
                        if let UpdaterState::Downloading { release, .. } = self.updater_state.clone() {
                            self.trigger_install_apk(release, path);
                        }
                    }
                    Err(e) => {
                        self.updater_state = UpdaterState::Error(e.clone());
                        self.show_toast(format!("Update failed: {e}"));
                    }
                },
                BgMsg::CastEnvLoaded(env) => {
                    self.cast_env = env;
                }
                BgMsg::CastPlaybackLoaded(pb) => {
                    self.cast_playback = pb;
                }
            }
        }

        // Drain Phone Wi-Fi Web Companion commands
        let cmds: Vec<WebCmd> = self.web_rx.try_iter().collect();
        for cmd in cmds {
            self.last_input_at = Instant::now();
            self.ambient_active = false;
            match cmd {
                WebCmd::ClearRam => self.spawn_clear_ram(ctx.clone()),
                WebCmd::ToggleOverlay => {
                    self.config.show_fps_meter = !self.config.show_fps_meter;
                    self.save_config();
                    let res = bridge::set_fps_overlay(
                        self.config.show_fps_meter,
                        self.config.overlay_flags(),
                    );
                    self.fps_overlay_active = res == "ON";
                    self.show_toast(if self.config.show_fps_meter {
                        "HUD Overlay ON"
                    } else {
                        "HUD Overlay OFF"
                    });
                }
                WebCmd::TriggerSleep => bridge::trigger_sleep(),
                WebCmd::SetCity(q) => {
                    if self
                        .geocoding_city
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        let guard_flag = self.geocoding_city.clone();
                        let tx = self.tx.clone();
                        let ctx_c = ctx.clone();
                        std::thread::spawn(move || {
                            let _guard = FlagGuard(guard_flag);
                            if let Some((lbl, lat, lon)) = weather::geocode_city(&q) {
                                let _ = tx.send(BgMsg::CityGeocoded(lbl, lat, lon));
                                ctx_c.request_repaint();
                            }
                        });
                    }
                }
                WebCmd::SetTheme(name) => {
                    self.config.astryx_theme = match name.as_str() {
                        "Y2k" => AstryxThemeId::Y2k,
                        "Matcha" => AstryxThemeId::Matcha,
                        "Neutral" => AstryxThemeId::Neutral,
                        _ => AstryxThemeId::Gothic,
                    };
                    self.save_config();
                    self.show_toast(format!("Theme: {}", self.config.astryx_theme.label()));
                }
                WebCmd::SetScene(name) => {
                    self.config.weather_scene = match name.as_str() {
                        "AuroraBorealis" => WeatherScene::AuroraBorealis,
                        "LiquidMesh" => WeatherScene::LiquidMesh,
                        "DeepSpace" => WeatherScene::DeepSpace,
                        "OceanCaustics" => WeatherScene::OceanCaustics,
                        "SolarPlasma" => WeatherScene::SolarPlasma,
                        "CyberGrid" => WeatherScene::CyberGrid,
                        "BiolumWave" => WeatherScene::BiolumWave,
                        "LiveEarth" => WeatherScene::LiveEarth,
                        "LiveUkSat" => WeatherScene::LiveUkSat,
                        "Rain" => WeatherScene::Rain,
                        "Storm" => WeatherScene::Storm,
                        "Snow" => WeatherScene::Snow,
                        "Fog" => WeatherScene::Fog,
                        "Cloudy" => WeatherScene::Cloudy,
                        "Golden" => WeatherScene::Golden,
                        "ClearDay" => WeatherScene::ClearDay,
                        "ClearNight" => WeatherScene::ClearNight,
                        _ => WeatherScene::Auto,
                    };
                    self.pending_custom_wallpaper = None;
                    self.invalidate_wallpaper();
                    self.save_config();
                    self.ensure_wallpaper(ctx.clone());
                    self.show_toast(format!("Wallpaper: {}", self.config.weather_scene.label()));
                }
                WebCmd::CustomWallpaperUploaded(path) => {
                    if weather::is_confined_regular_file(&path, &bridge::get_cache_dir()) {
                        self.pending_custom_wallpaper = Some(path.clone());
                        self.invalidate_wallpaper();
                        self.ensure_wallpaper(ctx.clone());
                    } else {
                        self.show_toast("Rejected invalid wallpaper path");
                    }
                }
                WebCmd::SetScreensaverStyle(name) => {
                    self.config.screensaver_style = ScreensaverStyle::from_name_or_legacy(&name);
                    self.save_config();
                    self.show_toast(format!(
                        "Screensaver Style: {}",
                        self.config.screensaver_style.label()
                    ));
                }
                WebCmd::ImportConfigJson(json) => {
                    if let Ok(cfg) = serde_json::from_str::<LauncherConfig>(&json) {
                        self.apply_restored_config(cfg, ctx);
                        self.show_toast("Restored backup configuration!");
                    }
                }
                WebCmd::CastVideoUrl(_url, title) => {
                    self.spawn_refresh_cast_env(ctx.clone());
                    self.show_toast(format!("Casting: {title}"));
                }
                WebCmd::CastPhotoUploaded(_path) => {
                    self.spawn_refresh_cast_env(ctx.clone());
                    self.show_toast("Displaying cast photo on TV");
                }
                WebCmd::CastPlayPause => {
                    self.spawn_refresh_cast_env(ctx.clone());
                }
                WebCmd::CastStop => {
                    self.spawn_refresh_cast_env(ctx.clone());
                    self.show_toast("Stopped Cast session");
                }
                WebCmd::ToggleAirPlay => {
                    self.config.airplay_enabled = !self.config.airplay_enabled;
                    if self.config.airplay_enabled {
                        self.airplay.start(
                            &self.config.airplay_name,
                            bridge::get_cache_dir(),
                            ctx.clone(),
                            self.config.airplay_video_enabled,
                            self.local_ip.clone(),
                        );
                        self.show_toast(format!(
                            "AirPlay ON ({})",
                            self.config.airplay_name
                        ));
                    } else {
                        self.airplay.stop();
                        self.show_toast("AirPlay Receiver OFF");
                    }
                    self.save_config();
                }
                WebCmd::SetAirPlayName(name) => {
                    let clean_name = sanitize_line(&name, 48);
                    if clean_name.is_empty() {
                        self.show_toast("Rejected invalid AirPlay name");
                    } else {
                        self.config.airplay_name = clean_name.clone();
                        if self.config.airplay_enabled {
                            self.airplay.start(
                                &self.config.airplay_name,
                                bridge::get_cache_dir(),
                                ctx.clone(),
                                self.config.airplay_video_enabled,
                                self.local_ip.clone(),
                            );
                        }
                        self.save_config();
                        self.show_toast(format!("AirPlay Name: {clean_name}"));
                    }
                }
            }
        }
    }

    fn visible_apps(&self) -> Vec<TvAppInfo> {
        let mut list: Vec<TvAppInfo> = self
            .apps
            .iter()
            .filter(|a| {
                if self.config.hidden_apps.contains(&a.package_name) {
                    return false;
                }
                if !self.config.show_system_apps && a.is_system_app && !a.is_leanback {
                    return false;
                }
                if !self.config.show_mobile_apps && !a.is_leanback {
                    return false;
                }
                true
            })
            .cloned()
            .collect();

        match self.config.sort_order {
            SortOrder::Alpha => {
                list.sort_by(|a, b| {
                    self.display_label(a)
                        .to_lowercase()
                        .cmp(&self.display_label(b).to_lowercase())
                });
            }
            SortOrder::Recent => {
                list.sort_by(|a, b| {
                    let ra = self
                        .config
                        .recents
                        .iter()
                        .position(|p| p == &a.package_name)
                        .unwrap_or(usize::MAX);
                    let rb = self
                        .config
                        .recents
                        .iter()
                        .position(|p| p == &b.package_name)
                        .unwrap_or(usize::MAX);
                    ra.cmp(&rb).then_with(|| {
                        self.display_label(a)
                            .to_lowercase()
                            .cmp(&self.display_label(b).to_lowercase())
                    })
                });
            }
        }

        // Apply custom app order if user has reordered apps
        if !self.config.custom_order.is_empty() {
            list.sort_by_key(|a| {
                self.config
                    .custom_order
                    .iter()
                    .position(|p| p == &a.package_name)
                    .unwrap_or(usize::MAX)
            });
        }

        // In Zenith Horizon, keep Pinned Favorites at the front in their exact pinned order
        if self.config.layout_style == LayoutStyle::Zenith && !self.config.favorites.is_empty() {
            list.sort_by_key(|a| {
                self.config
                    .favorites
                    .iter()
                    .position(|p| p == &a.package_name)
                    .unwrap_or(usize::MAX)
            });
        }

        list
    }

    fn favorite_apps(&self, visible: &[TvAppInfo]) -> Vec<TvAppInfo> {
        let mut favs = Vec::new();
        for pkg in &self.config.favorites {
            if let Some(app) = visible.iter().find(|a| &a.package_name == pkg) {
                favs.push(app.clone());
            }
        }
        favs
    }

    fn launch_app(&mut self, pkg: &str) {
        self.config.recents.retain(|p| p != pkg);
        self.config.recents.insert(0, pkg.to_string());
        self.config.recents.truncate(24);
        self.save_config();
        if !bridge::launch_app(pkg) {
            self.show_toast(format!("Could not launch {pkg}"));
        }
    }

    fn open_vpn_app(&mut self) {
        let vpn_pkg = self
            .apps
            .iter()
            .find(|a| {
                let p = a.package_name.to_lowercase();
                let l = a.label.to_lowercase();
                p.contains("nordvpn") || l.contains("nordvpn") || p.contains("vpn") || l.contains("vpn")
            })
            .map(|a| a.package_name.clone());

        if let Some(pkg) = vpn_pkg {
            self.launch_app(&pkg);
        } else {
            bridge::open_system_settings("network");
        }
    }

    fn toggle_favorite(&mut self, pkg: &str) {
        if let Some(pos) = self.config.favorites.iter().position(|p| p == pkg) {
            self.config.favorites.remove(pos);
            self.show_toast("Removed from Pinned Favorites");
        } else {
            self.config.favorites.push(pkg.to_string());
            self.show_toast("Pinned to Favorites");
        }
        self.save_config();
    }

    fn move_app_order(&mut self, pkg: &str, delta: isize) {
        if let Some(pos) = self.config.favorites.iter().position(|p| p == pkg) {
            let new_pos = (pos as isize + delta)
                .clamp(0, self.config.favorites.len().saturating_sub(1) as isize)
                as usize;
            if new_pos != pos {
                let item = self.config.favorites.remove(pos);
                self.config.favorites.insert(new_pos, item);
                self.save_config();
            }
            return;
        }
        // Reorder in custom_order (seeded from current visible apps if empty)
        if self.config.custom_order.is_empty() {
            self.config.custom_order = self
                .cached_visible
                .iter()
                .map(|a| a.package_name.clone())
                .collect();
        }
        if !self.config.custom_order.iter().any(|p| p == pkg) {
            self.config.custom_order.push(pkg.to_string());
        }
        if let Some(pos) = self.config.custom_order.iter().position(|p| p == pkg) {
            let new_pos = (pos as isize + delta)
                .clamp(0, self.config.custom_order.len().saturating_sub(1) as isize)
                as usize;
            if new_pos != pos {
                let item = self.config.custom_order.remove(pos);
                self.config.custom_order.insert(new_pos, item);
                self.save_config();
            }
        }
    }

    fn hide_app(&mut self, pkg: &str) {
        if !self.config.hidden_apps.contains(&pkg.to_string()) {
            self.config.hidden_apps.push(pkg.to_string());
            self.config.favorites.retain(|p| p != pkg);
            self.save_config();
            self.show_toast("App hidden (restore in Settings)");
        }
    }

    fn fmt_temp(&self, temp_c: i32) -> String {
        if self.use_fahrenheit {
            format!("{}°F", ((temp_c as f32 * 9.0 / 5.0) + 32.0).round() as i32)
        } else {
            format!("{temp_c}°C")
        }
    }

    fn handle_home_keys(
        &mut self,
        ctx: &egui::Context,
        favs: &[TvAppInfo],
        visible: &[TvAppInfo],
    ) {
        let mut left = false;
        let mut right = false;
        let mut up = false;
        let mut down = false;
        let mut select_pressed = false;
        let mut select_held = false;
        let mut select_released = false;
        let mut menu = false;

        ctx.input(|i| {
            left = i.key_pressed(Key::ArrowLeft);
            right = i.key_pressed(Key::ArrowRight);
            up = i.key_pressed(Key::ArrowUp);
            down = i.key_pressed(Key::ArrowDown);
            select_pressed = i.key_pressed(Key::Enter) || i.key_pressed(Key::Space);
            select_held = i.key_down(Key::Enter) || i.key_down(Key::Space);
            select_released = i.key_released(Key::Enter) || i.key_released(Key::Space);
            menu = i.key_pressed(Key::F1) || i.key_pressed(Key::M) || i.key_pressed(Key::Tab);
        });
        if bridge::take_menu_pressed() {
            menu = true;
        }
        // Clear any stray back press on home screen (keeps launcher open; or returns focus to apps if in top bar)
        if bridge::take_back_pressed() {
            if matches!(self.focus, FocusTarget::Dock(_) | FocusTarget::Weather) && !visible.is_empty() {
                self.focus = FocusTarget::App(0);
                self.focus_changed = true;
            }
        }

        let dock = self.dock_items();
        let on_app_tile = matches!(self.focus, FocusTarget::App(_) | FocusTarget::Fav(_));
        let on_settings_dock = matches!(
            self.focus,
            FocusTarget::Dock(pos) if dock.get(pos).map(|&(id, _)| id) == Some(6)
        );
        let mut select = false;

        if left || right || up || down {
            self.select_down_since = None;
            self.select_long_triggered = false;
        } else if on_app_tile || on_settings_dock {
            if select_pressed {
                if self.select_down_since.is_none() {
                    self.select_down_since = Some(Instant::now());
                    self.select_long_triggered = false;
                } else if !self.select_long_triggered {
                    // Android TV remote sends auto-repeat Enter while OK is held -> open options immediately!
                    self.select_long_triggered = true;
                    menu = true;
                }
            }
            if select_held {
                if let Some(since) = self.select_down_since {
                    if !self.select_long_triggered && since.elapsed() >= Duration::from_millis(380) {
                        self.select_long_triggered = true;
                        menu = true;
                    } else if !self.select_long_triggered {
                        ctx.request_repaint_after(Duration::from_millis(50));
                    }
                }
            }
            if select_released {
                if !self.select_long_triggered {
                    if let Some(since) = self.select_down_since {
                        if since.elapsed() >= Duration::from_millis(380) {
                            menu = true;
                        } else {
                            select = true;
                        }
                    }
                }
                self.select_down_since = None;
                self.select_long_triggered = false;
            }
        } else {
            self.select_down_since = None;
            self.select_long_triggered = false;
            select = select_pressed;
        }

        if !(left || right || up || down || select || menu) {
            return;
        }

        let dock_last = dock.len().saturating_sub(1);
        let settings_pos = self.settings_dock_pos();
        let has_weather = self.config.show_header && self.config.show_weather;
        let has_favs = !favs.is_empty();
        let app_len = visible.len();
        let cols = self.last_grid_cols.max(1);
        let prev = self.focus.clone();

        if select {
            match &self.focus {
                FocusTarget::Dock(pos) => {
                    if let Some(&(action_id, _)) = dock.get(*pos) {
                        self.trigger_dock_action(action_id, ctx);
                    }
                }
                FocusTarget::Weather => self.open_modal(ActiveModal::Weather),
                FocusTarget::Fav(i) => {
                    if let Some(a) = favs.get(*i) {
                        let pkg = a.package_name.clone();
                        self.launch_app(&pkg);
                    }
                }
                FocusTarget::App(i) => {
                    if let Some(a) = visible.get(*i) {
                        let pkg = a.package_name.clone();
                        self.launch_app(&pkg);
                    }
                }
                FocusTarget::RamPill => {
                    self.spawn_clear_ram(ctx.clone());
                }
            }
            return;
        }

        if menu {
            match &self.focus {
                FocusTarget::Dock(pos) if dock.get(*pos).map(|&(id, _)| id) == Some(6) => {
                    self.open_modal(ActiveModal::SettingsQuickMenu);
                }
                FocusTarget::Fav(i) => {
                    if let Some(a) = favs.get(*i) {
                        self.open_modal(ActiveModal::AppContext(a.package_name.clone()));
                    }
                }
                FocusTarget::App(i) => {
                    if let Some(a) = visible.get(*i) {
                        self.open_modal(ActiveModal::AppContext(a.package_name.clone()));
                    }
                }
                _ => {}
            }
            return;
        }

        let is_zenith = self.config.layout_style == LayoutStyle::Zenith;

        match self.focus.clone() {
            FocusTarget::Dock(i) => {
                let cur = i.min(dock_last);
                if left {
                    if cur > 0 {
                        self.focus = FocusTarget::Dock(cur - 1);
                    } else if has_weather {
                        // Weather pill sits center-top directly to the left of Dock(0)
                        self.focus = FocusTarget::Weather;
                    }
                } else if right {
                    self.focus = FocusTarget::Dock((cur + 1).min(dock_last));
                } else if down {
                    if is_zenith {
                        if app_len > 0 {
                            self.focus = FocusTarget::App(0);
                        }
                    } else if has_favs {
                        self.focus = FocusTarget::Fav(0);
                    } else if app_len > 0 {
                        self.focus = FocusTarget::App(0);
                    }
                }
            }
            FocusTarget::Weather => {
                if right {
                    self.focus = FocusTarget::Dock(settings_pos);
                } else if down {
                    if is_zenith {
                        if app_len > 0 {
                            self.focus = FocusTarget::App(0);
                        }
                    } else if has_favs {
                        self.focus = FocusTarget::Fav(0);
                    } else if app_len > 0 {
                        self.focus = FocusTarget::App(0);
                    }
                }
            }
            FocusTarget::Fav(i) => {
                if left {
                    self.focus = FocusTarget::Fav(i.saturating_sub(1));
                } else if right {
                    self.focus = FocusTarget::Fav((i + 1).min(favs.len().saturating_sub(1)));
                } else if up {
                    if has_weather {
                        self.focus = FocusTarget::Weather;
                    } else {
                        self.focus = FocusTarget::Dock(settings_pos);
                    }
                } else if down && app_len > 0 {
                    self.focus = FocusTarget::App(i.min(app_len - 1));
                }
            }
            FocusTarget::App(i) => {
                if is_zenith {
                    // Zenith Horizon: vertically centered horizontal row of floating circular icons
                    if left {
                        self.focus = FocusTarget::App(i.saturating_sub(1));
                    } else if right && i + 1 < app_len {
                        self.focus = FocusTarget::App(i + 1);
                    } else if up {
                        if has_weather {
                            self.focus = FocusTarget::Weather;
                        } else {
                            self.focus = FocusTarget::Dock(settings_pos);
                        }
                    } else if down {
                        self.last_app_idx = i;
                        self.focus = FocusTarget::RamPill;
                    }
                } else {
                    let col = i % cols;
                    let row = i / cols;
                    let total_rows = (app_len + cols - 1) / cols;
                    if left {
                        if col > 0 {
                            self.focus = FocusTarget::App(i - 1);
                        }
                    } else if right {
                        if col + 1 < cols && i + 1 < app_len {
                            self.focus = FocusTarget::App(i + 1);
                        }
                    } else if up {
                        if row > 0 {
                            self.focus = FocusTarget::App(i - cols);
                        } else if has_favs {
                            self.focus = FocusTarget::Fav(col.min(favs.len() - 1));
                        } else if has_weather {
                            self.focus = FocusTarget::Weather;
                        } else {
                            self.focus = FocusTarget::Dock(settings_pos);
                        }
                    } else if down {
                        if row + 1 < total_rows {
                            let next = (i + cols).min(app_len - 1);
                            self.focus = FocusTarget::App(next);
                        } else {
                            self.last_app_idx = i;
                            self.focus = FocusTarget::RamPill;
                        }
                    }
                }
            }
            FocusTarget::RamPill => {
                if up {
                    if app_len > 0 {
                        self.focus = FocusTarget::App(self.last_app_idx.min(app_len - 1));
                    } else {
                        self.focus = FocusTarget::Dock(settings_pos);
                    }
                }
            }
        }

        if self.focus != prev {
            self.focus_changed = true;
            self.focus_changed_at = Instant::now();
        }
    }

    fn draw_focus_effects(
        &self,
        ctx: &egui::Context,
        p: &egui::Painter,
        center: Pos2,
        radius: f32,
        focused: bool,
        accent: Color32,
    ) {
        if !focused || self.config.lightweight_mode {
            return;
        }
        match self.config.focus_anim {
            FocusAnimStyle::KineticRipple => {
                let elapsed = self.focus_changed_at.elapsed().as_secs_f32();
                if elapsed < 0.36 {
                    let frac = (elapsed / 0.36).clamp(0.0, 1.0);
                    let ease = 1.0 - (1.0 - frac).powi(3);
                    let r = radius + 2.0 + ease * 18.0;
                    let a = ((1.0 - frac) * 210.0) as u8;
                    p.circle_stroke(
                        center,
                        r,
                        Stroke::new(
                            2.4_f32 * (1.0 - frac * 0.5),
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a),
                        ),
                    );
                    ctx.request_repaint();
                }
            }
            FocusAnimStyle::AmbientGlow => {
                // Soft 3-ring radial spotlight bloom behind focused icon (zero blur cost)
                for (mult, alpha) in [(1.55, 22u8), (1.34, 38u8), (1.16, 58u8)] {
                    p.circle_filled(
                        center,
                        radius * mult,
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha),
                    );
                }
            }
            FocusAnimStyle::BreathingHalo => {
                let t = self.start_time.elapsed().as_secs_f32();
                let wave = (t * 3.2).sin() * 0.5 + 0.5;
                let r = radius + 4.0 + wave * 5.0;
                let a = (70.0 + wave * 110.0) as u8;
                p.circle_stroke(
                    center,
                    r,
                    Stroke::new(
                        2.2_f32,
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a),
                    ),
                );
            }
            FocusAnimStyle::MagneticWave | FocusAnimStyle::Minimal => {}
        }
    }

    fn resting_focus_motion(&self, focused: bool, focus_t: f32) -> (f32, f32) {
        if !focused
            || focus_t < 0.01
            || self.config.lightweight_mode
            || self.config.focus_anim == FocusAnimStyle::Minimal
        {
            return (0.0, 0.0);
        }
        let t = self.start_time.elapsed().as_secs_f32();
        let wave = (t * 2.1).sin();
        let float_y = wave * 2.4 * focus_t;
        let breath = (wave * 0.5 + 0.5) * focus_t;
        (float_y, breath)
    }

    fn draw_resting_focus_overlay(
        &self,
        _ctx: &egui::Context,
        p: &egui::Painter,
        center: Pos2,
        radius: f32,
        focused: bool,
        focus_t: f32,
        accent: Color32,
    ) {
        if !focused
            || focus_t < 0.01
            || self.config.lightweight_mode
            || self.config.focus_anim == FocusAnimStyle::Minimal
        {
            return;
        }
        let t = self.start_time.elapsed().as_secs_f32();
        let base_ang = t * 1.45;
        let rim_r = radius + 0.4;

        // Primary liquid-glass specular comet arc orbiting the focused rim
        const SEGS: usize = 10;
        let sweep = 1.05_f32; // ~60 degrees
        for i in 0..SEGS {
            let f0 = i as f32 / SEGS as f32;
            let f1 = (i + 1) as f32 / SEGS as f32;
            let a0 = base_ang - sweep * (1.0 - f0);
            let a1 = base_ang - sweep * (1.0 - f1);
            let p0 = center + Vec2::new(a0.cos() * rim_r, a0.sin() * rim_r);
            let p1 = center + Vec2::new(a1.cos() * rim_r, a1.sin() * rim_r);
            // Smooth fade-in tail to crisp luminous specular head
            let intensity = (f1 * f1) * focus_t;
            let mix_white = f1.powf(1.6);
            let r = (accent.r() as f32 * (1.0 - mix_white) + 255.0 * mix_white) as u8;
            let g = (accent.g() as f32 * (1.0 - mix_white) + 255.0 * mix_white) as u8;
            let b = (accent.b() as f32 * (1.0 - mix_white) + 255.0 * mix_white) as u8;
            let alpha = (intensity * 235.0) as u8;
            let width = (1.2 + f1 * 2.2) * focus_t;
            p.line_segment(
                [p0, p1],
                Stroke::new(width, Color32::from_rgba_unmultiplied(r, g, b, alpha)),
            );
        }

        // Subtle opposing refractive glass glint on the opposite rim
        let opp_ang = base_ang + std::f32::consts::PI;
        let opp_sweep = 0.55_f32;
        for i in 0..5 {
            let f0 = i as f32 / 5.0;
            let f1 = (i + 1) as f32 / 5.0;
            let a0 = opp_ang - opp_sweep * (1.0 - f0);
            let a1 = opp_ang - opp_sweep * (1.0 - f1);
            let p0 = center + Vec2::new(a0.cos() * rim_r, a0.sin() * rim_r);
            let p1 = center + Vec2::new(a1.cos() * rim_r, a1.sin() * rim_r);
            let alpha = (f1 * 95.0 * focus_t) as u8;
            p.line_segment(
                [p0, p1],
                Stroke::new(1.6_f32 * focus_t, Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
            );
        }
    }

    fn draw_background(&self, ctx: &egui::Context, rect: Rect) -> bool {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let scene = self.active_scene();

        let t = self.start_time.elapsed().as_secs_f32();
        let motion = self.config.live_sky_motion
            && !self.config.lightweight_mode
            && matches!(self.modal, ActiveModal::None | ActiveModal::Theme);

        // Hardware-accelerated OpenGL ES fragment shaders run first so live wallpapers
        // render at full native TV frame rate with zero CPU circle tessellation.
        if scene.is_procedural_shader() {
            crate::shader_wallpapers::paint_shader_wallpaper(
                Arc::clone(&self.shader_wallpapers),
                &painter,
                rect,
                scene,
                self.config.accent(),
                self.config.accent2(),
                motion,
                self.config.lightweight_mode,
            );
        } else if let Some((loaded_scene, _, tex)) = &self.wallpaper_tex {
            let tex_sz = tex.size_vec2();
            if tex_sz.x > 0.0 && tex_sz.y > 0.0 {
                if *loaded_scene == WeatherScene::LiveEarth {
                    // Pitch-black deep space backdrop with live Earth centered
                    painter.rect_filled(rect, 0.0, Color32::from_rgb(2, 4, 10));
                    let globe_side = rect.height() * 0.94;
                    let drift_x = if motion { (t * 0.02).sin() * 4.0 } else { 0.0 };
                    let globe_rect = Rect::from_center_size(
                        rect.center() + Vec2::new(drift_x, -6.0),
                        Vec2::splat(globe_side),
                    );
                    painter.image(
                        tex.id(),
                        globe_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    let screen_aspect = rect.width() / rect.height().max(1.0);
                    let img_aspect = tex_sz.x / tex_sz.y;
                    let mut uv = if img_aspect > screen_aspect {
                        let frac = screen_aspect / img_aspect;
                        let pad = (1.0 - frac) * 0.5;
                        Rect::from_min_max(Pos2::new(pad, 0.0), Pos2::new(1.0 - pad, 1.0))
                    } else {
                        let frac = img_aspect / screen_aspect;
                        let pad = (1.0 - frac) * 0.5;
                        Rect::from_min_max(Pos2::new(0.0, pad), Pos2::new(1.0, 1.0 - pad))
                    };
                    // Zero-cost real-time cinematic sky drift via gentle UV pan
                    if motion {
                        let inset = 0.010;
                        let dx = (t * 0.018).sin() * inset;
                        let dy = (t * 0.012).cos() * (inset * 0.5);
                        uv = Rect::from_min_max(
                            Pos2::new(
                                (uv.min.x + inset + dx).clamp(0.0, 0.45),
                                (uv.min.y + inset + dy).clamp(0.0, 0.45),
                            ),
                            Pos2::new(
                                (uv.max.x - inset + dx).clamp(0.55, 1.0),
                                (uv.max.y - inset + dy).clamp(0.55, 1.0),
                            ),
                        );
                    }
                    painter.image(tex.id(), rect, uv, Color32::WHITE);
                }
            }
        } else {
            // Fallback atmospheric gradient while wallpaper downloads
            let (top_c, bot_c) = match scene {
                WeatherScene::ClearDay | WeatherScene::Auto | WeatherScene::LiveUkSat => {
                    (Color32::from_rgb(16, 46, 94), Color32::from_rgb(10, 18, 36))
                }
                WeatherScene::Golden => {
                    (Color32::from_rgb(82, 44, 62), Color32::from_rgb(18, 16, 30))
                }
                WeatherScene::ClearNight | WeatherScene::LiveEarth => {
                    (Color32::from_rgb(4, 8, 22), Color32::from_rgb(2, 4, 10))
                }
                WeatherScene::Cloudy | WeatherScene::Fog => {
                    (Color32::from_rgb(30, 38, 52), Color32::from_rgb(12, 16, 24))
                }
                WeatherScene::Rain => {
                    (Color32::from_rgb(18, 28, 46), Color32::from_rgb(8, 12, 22))
                }
                WeatherScene::Storm => {
                    (Color32::from_rgb(16, 16, 34), Color32::from_rgb(6, 8, 16))
                }
                WeatherScene::Snow => {
                    (Color32::from_rgb(28, 42, 66), Color32::from_rgb(12, 18, 30))
                }
                _ => (Color32::from_rgb(10, 16, 32), Color32::from_rgb(5, 8, 16)),
            };
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(rect.left_top(), top_c);
            mesh.colored_vertex(rect.right_top(), top_c);
            mesh.colored_vertex(rect.right_bottom(), bot_c);
            mesh.colored_vertex(rect.left_bottom(), bot_c);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            painter.add(egui::Shape::mesh(mesh));
        }

        // Auto Night Dimming (22:00 - 06:29 London UK time, zero allocations)
        if self.config.auto_night_dim {
            let now = Local::now();
            let mins = now.hour() * 60 + now.minute();
            if mins >= 22 * 60 || mins < 6 * 60 + 30 {
                painter.rect_filled(
                    rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(4, 6, 14, 72),
                );
            }
        }

        // Real-time 60fps GPU atmospheric weather effects (3-depth parallax rain, glass droplets,
        // forked lightning, cinema bokeh snow, volumetric clouds/fog, god-rays & spectral stars)
        let allow_fx = matches!(self.modal, ActiveModal::None | ActiveModal::Theme);
        let fx_target: Option<(WeatherScene, bool)> = if allow_fx {
            match scene {
                WeatherScene::ClearDay
                | WeatherScene::Golden
                | WeatherScene::ClearNight
                | WeatherScene::Cloudy
                | WeatherScene::Fog
                | WeatherScene::Rain
                | WeatherScene::Storm
                | WeatherScene::Snow
                | WeatherScene::LiveEarth => Some((scene, false)),
                WeatherScene::LiveUkSat | WeatherScene::CustomLocal if self.config.weather_fx_overlay => {
                    self.weather.as_ref().and_then(|w| match w.scene {
                        WeatherScene::Rain
                        | WeatherScene::Storm
                        | WeatherScene::Snow
                        | WeatherScene::Fog
                        | WeatherScene::Cloudy
                        | WeatherScene::Golden
                        | WeatherScene::ClearDay
                        | WeatherScene::ClearNight => Some((w.scene, true)),
                        _ => None,
                    })
                }
                _ => None,
            }
        } else {
            None
        };

        let mut need_continuous_repaint = motion && allow_fx;
        if let Some((fx_scene, overlay_only)) = fx_target {
            let (wind_kmh, humidity) = self
                .weather
                .as_ref()
                .map(|w| (w.wind_kmh as f32, w.humidity as f32))
                .unwrap_or((16.0, 72.0));
            let fx_params = WeatherFxParams {
                scene: fx_scene,
                t,
                wind_kmh,
                humidity,
                motion,
                lightweight: self.config.lightweight_mode,
                overlay_only,
            };
            if weather_fx::draw_weather_effects(&painter, rect, &fx_params) {
                need_continuous_repaint = true;
            }
        }

        need_continuous_repaint
    }

    fn snap_cadence_fps(&self, desired: f32) -> f32 {
        let max_hz = self.max_display_hz.max(24.0);
        if self.config.allow_vrr && self.vrr_supported {
            const VRR_STEPS: [f32; 8] = [24.0, 30.0, 40.0, 48.0, 60.0, 90.0, 120.0, 144.0];
            let capped = desired.min(max_hz);
            let mut best = 24.0_f32.min(max_hz);
            for step in VRR_STEPS {
                if step <= max_hz + 0.5 && step <= capped + 0.5 {
                    best = step;
                }
            }
            best.min(max_hz).max(20.0)
        } else {
            let mut best = max_hz;
            let mut found_floor = max_hz;
            for d in 1u32..=6 {
                let cand = max_hz / d as f32;
                if cand >= 19.5 {
                    found_floor = cand;
                    if cand <= desired * 1.05 {
                        best = cand;
                        break;
                    }
                }
            }
            best.max(found_floor.min(20.0)).min(max_hz)
        }
    }

    fn compute_optimal_bg_fps(&self, resting_focus_anim: bool) -> f32 {
        let max_hz = self.max_display_hz.max(60.0);
        if !self.config.auto_bg_fps {
            return max_hz;
        }
        let vrr = self.config.allow_vrr && self.vrr_supported;
        let tier = self.adaptive_bg_tier.min(2) as usize;
        let mut scene = self.active_scene();
        if matches!(scene, WeatherScene::LiveUkSat | WeatherScene::CustomLocal)
            && self.config.weather_fx_overlay
        {
            if let Some(w) = &self.weather {
                if matches!(
                    w.scene,
                    WeatherScene::Rain
                        | WeatherScene::Storm
                        | WeatherScene::Snow
                        | WeatherScene::Fog
                        | WeatherScene::Cloudy
                        | WeatherScene::Golden
                        | WeatherScene::ClearDay
                        | WeatherScene::ClearNight
                ) {
                    scene = w.scene;
                }
            }
        }
        let mut desired = match scene {
            WeatherScene::Rain | WeatherScene::Storm | WeatherScene::Snow => {
                [max_hz.min(120.0), if vrr { 48.0 } else { 60.0 }, 30.0][tier]
            }
            s if s.is_procedural_shader() => {
                [60.0, if vrr { 48.0 } else { 60.0 }, 30.0][tier]
            }
            WeatherScene::ClearNight
            | WeatherScene::Cloudy
            | WeatherScene::Fog
            | WeatherScene::ClearDay
            | WeatherScene::Golden => {
                [60.0, if vrr { 40.0 } else { 30.0 }, 24.0][tier]
            }
            WeatherScene::LiveUkSat | WeatherScene::LiveEarth | WeatherScene::CustomLocal => {
                [if vrr { 40.0 } else { 30.0 }, 30.0, 24.0][tier]
            }
            _ => [30.0, 24.0, 24.0][tier],
        };
        if resting_focus_anim {
            let floor = if tier >= 2 {
                24.0
            } else if vrr && tier == 0 {
                40.0
            } else {
                30.0
            };
            desired = desired.max(floor);
        }
        self.snap_cadence_fps(desired)
    }

    fn apply_frame_pacing(
        &mut self,
        ctx: &egui::Context,
        frame_start: Instant,
        wants_high_fps: bool,
        wants_bg_anim: bool,
        ambient_mode: bool,
    ) {
        let cpu_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
        self.cpu_time_ms_ema = self.cpu_time_ms_ema * 0.85 + cpu_ms * 0.15;

        self.fps_frame_count = self.fps_frame_count.saturating_add(1);
        let win_s = self.fps_window_start.elapsed().as_secs_f32();
        if win_s >= 0.45 {
            self.fps_current = (self.fps_frame_count as f32 / win_s).clamp(1.0, 240.0);
            self.fps_frame_count = 0;
            self.fps_window_start = Instant::now();
        }

        if self.vrr_supported && self.last_hz_poll.elapsed() >= Duration::from_secs(1) {
            self.display_hz = bridge::get_refresh_rate();
            self.last_hz_poll = Instant::now();
        }

        if self.config.auto_bg_fps && wants_bg_anim && !wants_high_fps && !ambient_mode {
            let budget_ms = 1000.0 / self.adaptive_bg_fps.max(20.0);
            let running_vsync =
                self.adaptive_bg_fps >= self.display_hz.min(self.max_display_hz) - 2.0;
            let overloaded = self.cpu_time_ms_ema > budget_ms * 0.72
                || (running_vsync && self.frame_time_ms_ema > budget_ms * 1.22);
            if overloaded
                && self.adaptive_bg_tier < 2
                && self.last_tier_change_at.elapsed() >= Duration::from_millis(1500)
            {
                self.adaptive_bg_tier += 1;
                self.last_tier_change_at = Instant::now();
            } else if self.adaptive_bg_tier > 0
                && self.cpu_time_ms_ema < budget_ms * 0.45
                && (!running_vsync || self.frame_time_ms_ema <= budget_ms * 1.08)
                && self.last_tier_change_at.elapsed() >= Duration::from_secs(4)
            {
                self.adaptive_bg_tier -= 1;
                self.last_tier_change_at = Instant::now();
            }
        }

        let target_fps = if ambient_mode {
            0.0
        } else if wants_high_fps {
            self.max_display_hz.max(60.0)
        } else if wants_bg_anim {
            self.adaptive_bg_fps
        } else {
            0.0
        };
        let vsync_paced =
            !ambient_mode && target_fps >= self.display_hz.min(self.max_display_hz) - 2.0;

        if self.config.allow_vrr && self.vrr_supported {
            let ramp_up = target_fps > self.last_vrr_vote_hz + 1.0;
            let step_down = (target_fps < self.last_vrr_vote_hz - 1.0 || (target_fps == 0.0 && self.last_vrr_vote_hz > 0.0))
                && (ambient_mode || self.last_vrr_vote_at.elapsed() >= Duration::from_millis(1500));
            if self.last_vrr_vote_hz < 0.0 || ramp_up || step_down {
                bridge::set_target_frame_rate(target_fps);
                self.last_vrr_vote_hz = target_fps;
                self.last_vrr_vote_at = Instant::now();
            }
        }

        if ambient_mode {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if vsync_paced {
            ctx.request_repaint();
        } else if target_fps >= 1.0 {
            let period_ms = (1000.0 / target_fps).round() as u64;
            let elapsed_ms = frame_start.elapsed().as_millis() as u64;
            let wait_ms = period_ms.saturating_sub(elapsed_ms + 5).max(4);
            ctx.request_repaint_after(Duration::from_millis(wait_ms));
        } else {
            let subsec_ms = Local::now().timestamp_subsec_millis().min(999) as u64;
            let mut wait_ms = (1000 - subsec_ms).max(16);
            if self.toast.is_some() {
                wait_ms = wait_ms.min(250);
            }
            if self.startup_pending {
                wait_ms = wait_ms.min(200);
            }
            ctx.request_repaint_after(Duration::from_millis(wait_ms));
        }

        self.last_frame_was_paced_anim = target_fps >= 1.0 && vsync_paced;
        self.last_frame_start = frame_start;
    }

    fn draw_weather_icon(p: &egui::Painter, c: Pos2, condition: &str, scale: f32, t: f32) {
        weather_fx::draw_vector_weather_icon(p, c, condition, scale, t);
    }

    fn draw_action_icon(p: &egui::Painter, c: Pos2, id: &str, color: Color32) {
        let s = Stroke::new(1.6_f32, color);
        match id {
            "open" => {
                p.add(egui::Shape::convex_polygon(
                    vec![
                        c + Vec2::new(-3.5, -5.0),
                        c + Vec2::new(5.0, 0.0),
                        c + Vec2::new(-3.5, 5.0),
                    ],
                    color,
                    Stroke::NONE,
                ));
            }
            "pin" => {
                let mut pts = Vec::new();
                for k in 0..10 {
                    let r = if k % 2 == 0 { 6.0 } else { 2.6 };
                    let a = -std::f32::consts::FRAC_PI_2 + k as f32 * std::f32::consts::TAU / 10.0;
                    pts.push(c + Vec2::new(a.cos() * r, a.sin() * r));
                }
                p.add(egui::Shape::closed_line(pts, s));
            }
            "left" => {
                p.line_segment([c + Vec2::new(4.5, 0.0), c + Vec2::new(-4.5, 0.0)], s);
                p.add(egui::Shape::line(
                    vec![c + Vec2::new(-1.0, -4.0), c + Vec2::new(-4.8, 0.0), c + Vec2::new(-1.0, 4.0)],
                    s,
                ));
            }
            "right" => {
                p.line_segment([c + Vec2::new(-4.5, 0.0), c + Vec2::new(4.5, 0.0)], s);
                p.add(egui::Shape::line(
                    vec![c + Vec2::new(1.0, -4.0), c + Vec2::new(4.8, 0.0), c + Vec2::new(1.0, 4.0)],
                    s,
                ));
            }
            "rename" => {
                p.line_segment([c + Vec2::new(-4.5, 4.5), c + Vec2::new(4.0, -4.0)], Stroke::new(2.0_f32, color));
                p.line_segment([c + Vec2::new(-5.0, 5.0), c + Vec2::new(-2.0, 5.0)], s);
            }
            "hide" => Self::draw_setting_icon(p, c, 12, color),
            "info" => {
                p.circle_stroke(c, 5.8, s);
                p.circle_filled(c + Vec2::new(0.0, -2.4), 1.1, color);
                p.line_segment([c + Vec2::new(0.0, -0.3), c + Vec2::new(0.0, 3.2)], Stroke::new(1.8_f32, color));
            }
            "force_stop" => {
                p.circle_stroke(c, 5.8, s);
                p.rect_filled(
                    Rect::from_center_size(c, Vec2::splat(4.8)),
                    CornerRadius::same(1),
                    color,
                );
            }
            "uninstall" => {
                p.line_segment([c + Vec2::new(-5.0, -3.5), c + Vec2::new(5.0, -3.5)], s);
                p.rect_stroke(
                    Rect::from_center_size(c + Vec2::new(0.0, 1.2), Vec2::new(7.5, 8.2)),
                    CornerRadius::same(1),
                    s,
                    egui::StrokeKind::Middle,
                );
                p.line_segment([c + Vec2::new(-2.0, -5.2), c + Vec2::new(2.0, -5.2)], s);
            }
            _ => {
                p.circle_stroke(c, 4.5, s);
            }
        }
    }

    fn draw_theme_icon(p: &egui::Painter, c: Pos2, row: usize, color: Color32, accent: Color32) {
        let s = Stroke::new(1.5_f32, color);
        match row {
            // Astryx Theme: 4-swatch grid
            0 => Self::draw_dock_icon(p, c, 3, color),
            // Live Weather Wallpaper Scene: sun + rays
            1 => Self::draw_setting_icon(p, c, 4, color),
            // Accent Color: glowing accent orb with ring
            2 => {
                p.circle_filled(c, 4.5, accent);
                p.circle_stroke(c, 6.2, Stroke::new(1.3_f32, color));
            }
            // 60fps Focus Animation: concentric ripple rings
            3 => {
                p.circle_filled(c, 2.0, color);
                p.circle_stroke(c, 4.5, Stroke::new(1.2_f32, color));
                p.circle_stroke(
                    c,
                    6.8,
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 150)),
                );
            }
            // Modal Pop-In Animation: layered pop-up frames
            4 => {
                p.rect_stroke(
                    Rect::from_center_size(c + Vec2::new(-1.5, 1.5), Vec2::new(8.5, 6.5)),
                    CornerRadius::same(2),
                    Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 140)),
                    egui::StrokeKind::Middle,
                );
                p.rect_stroke(
                    Rect::from_center_size(c + Vec2::new(1.5, -1.5), Vec2::new(8.5, 6.5)),
                    CornerRadius::same(2),
                    s,
                    egui::StrokeKind::Middle,
                );
            }
            // Menu Transparency: overlapping glass circles
            5 => {
                p.circle_stroke(c + Vec2::new(-2.4, 0.0), 4.4, s);
                p.circle_filled(
                    c + Vec2::new(2.4, 0.0),
                    4.4,
                    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90),
                );
                p.circle_stroke(c + Vec2::new(2.4, 0.0), 4.4, s);
            }
            // Menu Opacity: contrast dial
            6 => {
                p.circle_stroke(c, 5.6, s);
                p.rect_filled(
                    Rect::from_min_max(c + Vec2::new(0.0, -4.6), c + Vec2::new(4.8, 4.6)),
                    CornerRadius::same(2),
                    color,
                );
            }
            // Background Blur: soft bokeh dots
            7 => {
                p.circle_filled(c + Vec2::new(-3.0, -2.0), 2.8, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 170));
                p.circle_filled(c + Vec2::new(3.2, -1.2), 2.2, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 130));
                p.circle_filled(c + Vec2::new(0.2, 3.2), 2.6, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 210));
            }
            // Real-Time Sky Motion: flowing wind/sky waves
            _ => {
                p.line_segment([c + Vec2::new(-5.5, -2.8), c + Vec2::new(3.5, -2.8)], s);
                p.line_segment([c + Vec2::new(-3.5, 0.2), c + Vec2::new(5.5, 0.2)], s);
                p.line_segment([c + Vec2::new(-5.0, 3.2), c + Vec2::new(2.5, 3.2)], s);
            }
        }
    }

    fn setting_icon_color(kind: usize) -> Color32 {
        match kind {
            0 => Color32::from_rgb(56, 189, 248),   // Layout: Sky Cyan
            1 => Color32::from_rgb(168, 85, 247),   // Icon Size: Violet
            2 => Color32::from_rgb(129, 140, 248),  // Sort: Indigo
            3 | 6 => Color32::from_rgb(96, 165, 250), // Clock: Electric Blue
            4 => Color32::from_rgb(251, 191, 36),   // Weather / City: Sun Gold
            5 => Color32::from_rgb(244, 114, 182),  // Labels: Rose Pink
            7 => Color32::from_rgb(52, 211, 153),   // Status / Now Playing: Emerald
            8 => Color32::from_rgb(192, 132, 252),  // Night Dim / Ambient: Lavender
            9 => Color32::from_rgb(45, 212, 191),   // Mobile Apps: Teal
            10 => Color32::from_rgb(148, 163, 184), // System Apps: Cool Silver
            11 => Color32::from_rgb(74, 222, 128),  // Default Home: Mint Green
            12 => Color32::from_rgb(251, 113, 133), // Hidden Apps: Coral
            13 => Color32::from_rgb(56, 189, 248),  // App Updates: Bright Sky
            14 => Color32::from_rgb(52, 211, 153),  // HUD Overlay: Neon Emerald
            15 => Color32::from_rgb(255, 221, 0),   // Buy Me a Coffee: Coffee Gold
            16 => Color32::from_rgb(56, 189, 248),  // AirPlay & Google Cast: Sky Cyan
            100 | 202 => Color32::from_rgb(251, 146, 60), // Power / Display / GPU: Amber Orange
            101 => Color32::from_rgb(34, 211, 238), // RAM / CPU: Cyan
            102 => Color32::from_rgb(52, 211, 153), // Backup / Storage: Emerald
            200 => Color32::from_rgb(56, 189, 248), // Phone Companion / Network: Sky Blue
            201 => Color32::from_rgb(192, 132, 252), // Folders / Settings View: Purple
            _ => Color32::from_rgb(125, 211, 252),
        }
    }

    fn theme_icon_color(idx: usize, accent: Color32) -> Color32 {
        match idx {
            0 => Color32::from_rgb(168, 85, 247),  // Astryx Theme: Violet
            1 => Color32::from_rgb(251, 191, 36),  // Live Wallpaper: Sun Gold
            2 => accent,                           // Accent Color: Active Accent
            3 => Color32::from_rgb(34, 211, 238),  // Focus Animation: Electric Cyan
            4 => Color32::from_rgb(244, 114, 182), // Modal Pop-In: Rose Pink
            5 => Color32::from_rgb(56, 189, 248),  // Live Sky Motion: Sky Blue
            6 => Color32::from_rgb(45, 212, 191),  // Menu Transparency: Teal
            7 => Color32::from_rgb(129, 140, 248), // Glass Opacity: Indigo
            _ => Color32::from_rgb(192, 132, 252), // Backdrop Blur: Lavender
        }
    }

    fn draw_setting_icon(p: &egui::Painter, c: Pos2, kind: usize, color: Color32) {
        let s = Stroke::new(1.5_f32, color);
        match kind {
            // Layout Style: horizontal bar + bottom dock
            0 => {
                p.rect_stroke(Rect::from_center_size(c, Vec2::new(12.0, 9.0)), CornerRadius::same(2), s, egui::StrokeKind::Middle);
                p.line_segment([c + Vec2::new(-3.5, 2.2), c + Vec2::new(3.5, 2.2)], s);
            }
            // Icon Size: nested circles
            1 => {
                p.circle_stroke(c, 5.5, s);
                p.circle_filled(c, 2.2, color);
            }
            // Sort Order: 3 staggered horizontal bars
            2 => {
                p.line_segment([c + Vec2::new(-5.0, -3.5), c + Vec2::new(5.0, -3.5)], s);
                p.line_segment([c + Vec2::new(-5.0, 0.0), c + Vec2::new(2.5, 0.0)], s);
                p.line_segment([c + Vec2::new(-5.0, 3.5), c + Vec2::new(0.0, 3.5)], s);
            }
            // Clock / 24h Clock: circle + hands
            3 | 6 => {
                p.circle_stroke(c, 5.5, s);
                p.line_segment([c, c + Vec2::new(0.0, -3.2)], s);
                p.line_segment([c, c + Vec2::new(2.6, 1.0)], s);
            }
            // Weather: sun + rays
            4 => {
                p.circle_stroke(c, 3.0, s);
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::TAU / 8.0;
                    p.line_segment(
                        [c + Vec2::new(a.cos() * 4.5, a.sin() * 4.5), c + Vec2::new(a.cos() * 6.2, a.sin() * 6.2)],
                        Stroke::new(1.3_f32, color),
                    );
                }
            }
            // App Labels: "T" typography mark
            5 => {
                p.line_segment([c + Vec2::new(-4.5, -4.0), c + Vec2::new(4.5, -4.0)], Stroke::new(1.7_f32, color));
                p.line_segment([c + Vec2::new(0.0, -4.0), c + Vec2::new(0.0, 4.8)], Stroke::new(1.7_f32, color));
            }
            // Live Status Pill: signal bars
            7 => {
                p.line_segment([c + Vec2::new(-4.0, 4.0), c + Vec2::new(-4.0, 1.0)], Stroke::new(1.8_f32, color));
                p.line_segment([c + Vec2::new(0.0, 4.0), c + Vec2::new(0.0, -1.5)], Stroke::new(1.8_f32, color));
                p.line_segment([c + Vec2::new(4.0, 4.0), c + Vec2::new(4.0, -4.0)], Stroke::new(1.8_f32, color));
            }
            // Auto Night Dimming: crescent moon
            8 => {
                let mut pts = Vec::with_capacity(25);
                for step in 0..=24 {
                    let ang = -0.8 + (step as f32 / 24.0) * 4.2;
                    pts.push(c + Vec2::new(ang.cos() * 5.0, ang.sin() * 5.0));
                }
                p.add(egui::Shape::line(pts, Stroke::new(1.7_f32, color)));
            }
            // Mobile Apps: phone outline
            9 => {
                p.rect_stroke(Rect::from_center_size(c, Vec2::new(7.5, 11.5)), CornerRadius::same(2), s, egui::StrokeKind::Middle);
                p.circle_filled(c + Vec2::new(0.0, 3.6), 1.0, color);
            }
            // System Apps / RAM chip: square + pins
            10 | 101 => {
                p.rect_stroke(Rect::from_center_size(c, Vec2::splat(7.2)), CornerRadius::same(1), s, egui::StrokeKind::Middle);
                for d in [-2.0, 2.0] {
                    p.line_segment([c + Vec2::new(d, -3.8), c + Vec2::new(d, -5.8)], s);
                    p.line_segment([c + Vec2::new(d, 3.8), c + Vec2::new(d, 5.8)], s);
                    p.line_segment([c + Vec2::new(-3.8, d), c + Vec2::new(-5.8, d)], s);
                    p.line_segment([c + Vec2::new(3.8, d), c + Vec2::new(5.8, d)], s);
                }
            }
            // Default Home Launcher: house
            11 => {
                p.add(egui::Shape::line(
                    vec![c + Vec2::new(-5.5, 0.0), c + Vec2::new(0.0, -5.2), c + Vec2::new(5.5, 0.0)],
                    s,
                ));
                p.rect_stroke(Rect::from_center_size(c + Vec2::new(0.0, 2.4), Vec2::new(7.4, 5.2)), CornerRadius::same(1), s, egui::StrokeKind::Middle);
            }
            // Hidden Apps: eye outline
            12 => {
                p.add(egui::Shape::line(
                    vec![c + Vec2::new(-5.8, 0.0), c + Vec2::new(0.0, -3.8), c + Vec2::new(5.8, 0.0)],
                    s,
                ));
                p.add(egui::Shape::line(
                    vec![c + Vec2::new(-5.8, 0.0), c + Vec2::new(0.0, 3.8), c + Vec2::new(5.8, 0.0)],
                    s,
                ));
                p.circle_filled(c, 1.8, color);
            }
            // App Updates: crisp downward arrow into tray
            13 => {
                p.line_segment([c + Vec2::new(0.0, -5.2), c + Vec2::new(0.0, 1.8)], Stroke::new(1.7_f32, color));
                p.add(egui::Shape::line(
                    vec![c + Vec2::new(-3.2, -0.8), c + Vec2::new(0.0, 2.2), c + Vec2::new(3.2, -0.8)],
                    Stroke::new(1.7_f32, color),
                ));
                p.add(egui::Shape::line(
                    vec![
                        c + Vec2::new(-5.0, 2.8),
                        c + Vec2::new(-5.0, 5.0),
                        c + Vec2::new(5.0, 5.0),
                        c + Vec2::new(5.0, 2.8),
                    ],
                    s,
                ));
            }
            // FPS Meter: speedometer gauge arc + needle
            14 => {
                let mut pts = Vec::with_capacity(25);
                for step in 0..=24 {
                    let ang = std::f32::consts::PI * 0.85 + (step as f32 / 24.0) * std::f32::consts::PI * 1.3;
                    pts.push(c + Vec2::new(ang.cos() * 5.4, ang.sin() * 5.4));
                }
                p.add(egui::Shape::line(pts, s));
                p.line_segment([c + Vec2::new(0.0, 1.2), c + Vec2::new(3.6, -2.8)], Stroke::new(1.7_f32, color));
                p.circle_filled(c + Vec2::new(0.0, 1.2), 1.4, color);
            }
            // Buy Me a Coffee: coffee cup + handle + saucer
            15 => {
                p.rect_stroke(
                    Rect::from_center_size(c + Vec2::new(-1.0, 0.2), Vec2::new(7.4, 6.8)),
                    CornerRadius::same(2),
                    s,
                    egui::StrokeKind::Middle,
                );
                // Cup handle
                p.rect_stroke(
                    Rect::from_center_size(c + Vec2::new(4.0, 0.0), Vec2::new(2.8, 3.8)),
                    CornerRadius::same(2),
                    s,
                    egui::StrokeKind::Middle,
                );
                // Saucer + steam
                p.line_segment([c + Vec2::new(-5.2, 5.0), c + Vec2::new(4.2, 5.0)], s);
                p.line_segment([c + Vec2::new(-2.2, -4.4), c + Vec2::new(-2.2, -5.8)], Stroke::new(1.3_f32, color));
                p.line_segment([c + Vec2::new(0.6, -4.4), c + Vec2::new(0.6, -5.8)], Stroke::new(1.3_f32, color));
            }
            // Device / Display: TV monitor
            100 | 202 => {
                p.rect_stroke(Rect::from_center_size(c + Vec2::new(0.0, -1.0), Vec2::new(11.5, 7.6)), CornerRadius::same(2), s, egui::StrokeKind::Middle);
                p.line_segment([c + Vec2::new(-3.2, 4.8), c + Vec2::new(3.2, 4.8)], s);
            }
            // Storage drive: cylinder/box
            102 => {
                p.rect_stroke(Rect::from_center_size(c, Vec2::new(11.0, 7.5)), CornerRadius::same(2), s, egui::StrokeKind::Middle);
                p.circle_filled(c + Vec2::new(3.0, 0.0), 1.2, color);
                p.line_segment([c + Vec2::new(-3.5, 0.0), c + Vec2::new(0.5, 0.0)], s);
            }
            // Network shortcut: Wi-Fi
            200 => Self::draw_dock_icon(p, c, 0, color),
            // Apps shortcut: 4-square grid
            201 => Self::draw_dock_icon(p, c, 3, color),
            // AirPlay & Google Cast shortcut
            16 => Self::draw_dock_icon(p, c, 8, color),
            // System Settings shortcut: cog
            _ => Self::draw_dock_icon(p, c, 6, color),
        }
    }

    fn dock_items(&self) -> Vec<(usize, &'static str)> {
        let mut items = vec![(0, "Wi-Fi"), (1, "VPN"), (2, "Search")];
        if self.config.cast_enabled {
            items.push((8, "AirPlay & Cast"));
        }
        items.push((3, "Theme"));
        items.push((5, "Refresh"));
        items.push((6, "Settings"));
        items
    }

    fn settings_dock_pos(&self) -> usize {
        let dock = self.dock_items();
        dock.iter()
            .position(|&(id, _)| id == 6)
            .unwrap_or_else(|| dock.len().saturating_sub(1))
    }

    fn trigger_dock_action(&mut self, action_id: usize, ctx: &egui::Context) {
        match action_id {
            0 => bridge::open_system_settings("network"),
            1 => self.open_vpn_app(),
            2 => self.open_modal(ActiveModal::Search),
            3 => self.open_modal(ActiveModal::Theme),
            5 => self.force_refresh_all(ctx),
            6 => self.open_modal(ActiveModal::Settings),
            8 => {
                self.local_ip = bridge::get_local_ip();
                bridge::refresh_google_cast_discovery();
                self.spawn_refresh_cast_env(ctx.clone());
                self.open_modal(ActiveModal::CastHub);
            }
            _ => {}
        }
    }

    fn draw_dock_icon(painter: &egui::Painter, center: Pos2, idx: usize, color: Color32) {
        let s = Stroke::new(1.8_f32, color);
        match idx {
            0 => {
                // Wi-Fi arcs
                painter.circle_filled(center + Vec2::new(0.0, 5.5), 1.8, color);
                for r in [5.5, 9.5] {
                    let mut pts = Vec::with_capacity(21);
                    for step in 0..=20 {
                        let ang = -std::f32::consts::FRAC_PI_4 * 3.0
                            + (step as f32 / 20.0) * std::f32::consts::FRAC_PI_2;
                        pts.push(center + Vec2::new(ang.cos() * r, ang.sin() * r + 5.5));
                    }
                    painter.add(egui::Shape::line(pts, s));
                }
            }
            1 => {
                // VPN shield (subtle tinted fill + bold outline for clear green/red visibility)
                let pts = vec![
                    center + Vec2::new(0.0, -7.5),
                    center + Vec2::new(6.5, -4.5),
                    center + Vec2::new(5.5, 2.5),
                    center + Vec2::new(0.0, 7.5),
                    center + Vec2::new(-5.5, 2.5),
                    center + Vec2::new(-6.5, -4.5),
                ];
                painter.add(egui::Shape::convex_polygon(
                    pts.clone(),
                    Color32::from_rgba_unmultiplied(
                        color.r(),
                        color.g(),
                        color.b(),
                        ((color.a() as u16 * 72) / 255) as u8,
                    ),
                    Stroke::NONE,
                ));
                painter.add(egui::Shape::closed_line(pts, Stroke::new(2.0_f32, color)));
            }
            2 => {
                // Search magnifier
                painter.circle_stroke(center + Vec2::new(-1.5, -1.5), 5.2, s);
                painter.line_segment(
                    [center + Vec2::new(2.3, 2.3), center + Vec2::new(6.8, 6.8)],
                    Stroke::new(2.0_f32, color),
                );
            }
            3 => {
                // Theme 4-swatch diamond grid (clean, modern palette)
                let offsets = [
                    Vec2::new(-3.4, -3.4),
                    Vec2::new(3.4, -3.4),
                    Vec2::new(-3.4, 3.4),
                    Vec2::new(3.4, 3.4),
                ];
                for off in offsets {
                    painter.rect_filled(
                        Rect::from_center_size(center + off, Vec2::splat(4.6)),
                        1.5,
                        color,
                    );
                }
            }
            5 => {
                // Refresh circular arrow
                let mut pts = Vec::new();
                for step in 0..=14 {
                    let ang = -0.5 + (step as f32 / 14.0) * 5.0;
                    pts.push(center + Vec2::new(ang.cos() * 6.0, ang.sin() * 6.0));
                }
                painter.add(egui::Shape::line(pts, s));
                let tip = center + Vec2::new((-0.5f32).cos() * 6.0, (-0.5f32).sin() * 6.0);
                painter.line_segment([tip, tip + Vec2::new(-3.8, -0.5)], s);
                painter.line_segment([tip, tip + Vec2::new(0.5, -3.8)], s);
            }
            8 => {
                // AirPlay & Google Cast: TV screen with bottom-left cast waves + AirPlay triangle
                let screen_r = Rect::from_center_size(center + Vec2::new(0.0, -0.5), Vec2::new(14.0, 10.0));
                painter.add(egui::Shape::line(
                    vec![
                        Pos2::new(screen_r.left(), screen_r.top() + 2.5),
                        screen_r.left_top(),
                        screen_r.right_top(),
                        screen_r.right_bottom(),
                        Pos2::new(screen_r.left() + 6.8, screen_r.bottom()),
                    ],
                    s,
                ));
                let orig = Pos2::new(screen_r.left() + 0.4, screen_r.bottom() - 0.2);
                painter.circle_filled(orig, 1.3, color);
                for r in [3.3_f32, 5.8_f32] {
                    let mut pts = Vec::new();
                    for step in 0..=6 {
                        let ang = -(step as f32 / 6.0) * std::f32::consts::FRAC_PI_2;
                        pts.push(orig + Vec2::new(ang.cos() * r, ang.sin() * r));
                    }
                    painter.add(egui::Shape::line(pts, Stroke::new(1.5_f32, color)));
                }
                let tri = vec![
                    Pos2::new(center.x + 2.4, screen_r.bottom() - 1.2),
                    Pos2::new(center.x + 5.2, screen_r.bottom() + 2.6),
                    Pos2::new(center.x - 0.4, screen_r.bottom() + 2.6),
                ];
                painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
            }
            _ => {
                // Clean 8-tooth settings cog
                painter.circle_stroke(center, 4.2, Stroke::new(2.0_f32, color));
                for k in 0..8 {
                    let ang = k as f32 * std::f32::consts::TAU / 8.0;
                    painter.line_segment(
                        [
                            center + Vec2::new(ang.cos() * 5.2, ang.sin() * 5.2),
                            center + Vec2::new(ang.cos() * 7.8, ang.sin() * 7.8),
                        ],
                        Stroke::new(2.1_f32, color),
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_top_right_dock_pill(
        &mut self,
        ctx: &egui::Context,
        area_id: &str,
        anim_salt: &str,
        y_offset: f32,
        collapsed_sz: f32,
        slot_sz: f32,
        base_r: f32,
        dot_off: f32,
        corner_r: u8,
        expanded_pad_x: f32,
        expanded_pad_y: f32,
    ) {
        let accent = self.config.accent();
        let dock_fill = self.config.dock_fill();
        let lightweight = self.config.lightweight_mode;
        let t = self.start_time.elapsed().as_secs_f32();
        let pill_focused =
            self.modal == ActiveModal::None && matches!(self.focus, FocusTarget::Dock(_));
        let default_dock_pos = self.settings_dock_pos();
        let focused_pos = match self.focus {
            FocusTarget::Dock(pos) => pos,
            _ => default_dock_pos,
        };

        // C2-continuous damped spring integrator (silky ease + tiny organic settle on open, crisp close)
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.dock_pill_last)
            .as_secs_f32()
            .clamp(0.0, 0.033);
        self.dock_pill_last = now;
        let target = if pill_focused { 1.0_f32 } else { 0.0_f32 };
        let stiffness = 210.0_f32;
        let damping = if pill_focused { 24.6_f32 } else { 29.0_f32 };
        let sub_dt = dt * 0.5;
        for _ in 0..2 {
            let acc = (target - self.dock_pill_pos) * stiffness - self.dock_pill_vel * damping;
            self.dock_pill_vel += acc * sub_dt;
            self.dock_pill_pos += self.dock_pill_vel * sub_dt;
        }
        if (target - self.dock_pill_pos).abs() < 0.0015 && self.dock_pill_vel.abs() < 0.005 {
            self.dock_pill_pos = target;
            self.dock_pill_vel = 0.0;
        }
        let s = self.dock_pill_pos.max(0.0);
        let s01 = s.clamp(0.0, 1.0);

        let items = self.dock_items();
        let n = items.len();
        let gap = 4.0_f32;
        let full_icons_w = n as f32 * slot_sz + n.saturating_sub(1) as f32 * gap;
        let collapsed_w = collapsed_sz + 12.0;
        let collapsed_h = collapsed_sz + 12.0;
        let expanded_w = full_icons_w + expanded_pad_x * 2.0;
        let expanded_h = slot_sz + expanded_pad_y * 2.0;

        let pill_w = (collapsed_w + (expanded_w - collapsed_w) * s).max(collapsed_w);
        let pill_h = collapsed_h + (expanded_h - collapsed_h) * s01;

        let screen = ctx.screen_rect();
        let pill_right = screen.right() - 28.0;
        let pill_cy = screen.top() + y_offset + expanded_h * 0.5;
        let pill_rect = Rect::from_min_max(
            Pos2::new(pill_right - pill_w, pill_cy - pill_h * 0.5),
            Pos2::new(pill_right, pill_cy + pill_h * 0.5),
        );
        let collapsed_cx = pill_right - collapsed_w * 0.5;
        let icons_left = pill_right - expanded_pad_x - full_icons_w;

        let anim_slot = ctx.animate_value_with_time(
            egui::Id::new((anim_salt, "halo_slot")),
            focused_pos as f32,
            if s01 < 0.08 { 0.0 } else { 0.11 },
        );

        let ap_snap = self.airplay.snapshot();
        let is_casting_now = self.cast_playback.active
            || ap_snap.audio_active
            || ap_snap.video_active
            || ap_snap.photo_active;
        let has_badge = is_casting_now || self.has_update_available();

        let fade_alpha = |c: Color32, a: f32| -> Color32 {
            Color32::from_rgba_unmultiplied(
                c.r(),
                c.g(),
                c.b(),
                ((c.a() as f32) * a.clamp(0.0, 1.0)) as u8,
            )
        };

        let mut focus_collapsed = false;
        let mut clicked_action: Option<(usize, usize)> = None;

        let area_w = expanded_w + 18.0;
        let area_h = expanded_h + 12.0;
        let area_x = pill_right - area_w + 6.0;
        let area_y = screen.top() + y_offset - 6.0;

        egui::Area::new(egui::Id::new(area_id))
            .fixed_pos(Pos2::new(area_x, area_y))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let _ = ui.allocate_exact_size(Vec2::new(area_w, area_h), Sense::hover());

                let border_w = 1.0_f32 + 0.6_f32 * s01;
                let border_col = Color32::from_rgba_unmultiplied(
                    (255.0 + (accent.r() as f32 - 255.0) * s01) as u8,
                    (255.0 + (accent.g() as f32 - 255.0) * s01) as u8,
                    (255.0 + (accent.b() as f32 - 255.0) * s01) as u8,
                    (44.0 + 156.0 * s01) as u8,
                );

                // Fixed subpixel-pinned pill shell (zero 1-frame right-edge lag)
                {
                    let p = ui.painter();
                    if s01 > 0.02 {
                        p.rect_stroke(
                            pill_rect.expand(1.5),
                            CornerRadius::same(corner_r.saturating_add(1)),
                            Stroke::new(
                                3.0_f32,
                                Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    (24.0 * s01) as u8,
                                ),
                            ),
                            egui::StrokeKind::Outside,
                        );
                    }
                    p.rect_filled(pill_rect, CornerRadius::same(corner_r), dock_fill);
                    p.rect_stroke(
                        pill_rect,
                        CornerRadius::same(corner_r),
                        Stroke::new(border_w, border_col),
                        egui::StrokeKind::Inside,
                    );
                }

                // 1. Collapsed ••• trigger with gentle wave bob & pulsing live badge
                let dots_alpha = (1.0 - (s01 / 0.32).clamp(0.0, 1.0)).powi(2);
                if dots_alpha > 0.01 {
                    let trig_center = Pos2::new(collapsed_cx, pill_cy);
                    let tp = ui.painter();
                    tp.circle_filled(
                        trig_center,
                        collapsed_sz * 0.44 * (0.72 + 0.28 * dots_alpha),
                        Color32::from_rgba_unmultiplied(
                            255,
                            255,
                            255,
                            (18.0 * dots_alpha) as u8,
                        ),
                    );
                    for i in -1..=1 {
                        let wave = if lightweight {
                            0.0
                        } else {
                            (t * 2.4 - i as f32 * 0.75).sin()
                        };
                        let dot_pos = trig_center + Vec2::new(i as f32 * 4.5, wave * 1.15);
                        let dot_r =
                            1.5 + if lightweight { 0.0 } else { (wave * 0.5 + 0.5) * 0.25 };
                        tp.circle_filled(
                            dot_pos,
                            dot_r,
                            Color32::from_rgba_unmultiplied(
                                220,
                                230,
                                245,
                                (255.0 * dots_alpha) as u8,
                            ),
                        );
                    }
                    if has_badge {
                        let badge_c = Pos2::new(
                            trig_center.x + collapsed_sz * 0.5 - dot_off,
                            trig_center.y - collapsed_sz * 0.5 + dot_off,
                        );
                        let badge_col = Color32::from_rgb(52, 211, 153);
                        tp.circle_filled(badge_c, 3.4, fade_alpha(badge_col, dots_alpha));
                        if !lightweight {
                            let ring_phase = (t * 0.85).fract();
                            let ring_alpha = (1.0 - ring_phase).powi(2) * 0.65 * dots_alpha;
                            if ring_alpha > 0.02 {
                                tp.circle_stroke(
                                    badge_c,
                                    3.4 + ring_phase * 4.4,
                                    Stroke::new(1.2_f32, fade_alpha(badge_col, ring_alpha)),
                                );
                            }
                        }
                    }
                }

                if s01 < 0.25 {
                    let hit = ui.interact(
                        pill_rect,
                        egui::Id::new((anim_salt, "collapsed_hit")),
                        Sense::click(),
                    );
                    if hit.clicked() {
                        focus_collapsed = true;
                    }
                    hit.on_hover_text("Expand Quick Actions");
                }

                // 2. Fan-out gliding icons + shared-element sliding focus halo (unclipped)
                if s01 > 0.04 {
                    let halo_alpha = ((s01 - 0.10) / 0.45).clamp(0.0, 1.0);
                    if halo_alpha > 0.01 {
                        let breath = if pill_focused && !lightweight {
                            (t * 2.6).sin() * 0.5 + 0.5
                        } else {
                            0.0
                        };
                        let halo_final_cx =
                            icons_left + anim_slot * (slot_sz + gap) + slot_sz * 0.5;
                        let halo_cx = collapsed_cx + (halo_final_cx - collapsed_cx) * s;
                        let halo_center = Pos2::new(halo_cx, pill_cy - 1.4 * s01);
                        let halo_r = (base_r + 1.8 + breath * 0.4) * (0.78 + 0.22 * s01);
                        let halo_p = ui.painter();
                        halo_p.circle_filled(
                            halo_center,
                            halo_r,
                            Color32::from_rgba_unmultiplied(
                                accent.r(),
                                accent.g(),
                                accent.b(),
                                (76.0 * halo_alpha) as u8,
                            ),
                        );
                        halo_p.circle_stroke(
                            halo_center,
                            halo_r,
                            Stroke::new(1.8_f32, fade_alpha(accent, halo_alpha)),
                        );
                        let mut spec_pts = Vec::with_capacity(9);
                        for s_i in 0..=8 {
                            let ang = -std::f32::consts::PI * 0.78
                                + (s_i as f32 / 8.0) * std::f32::consts::PI * 0.56;
                            spec_pts.push(
                                halo_center
                                    + Vec2::new(
                                        ang.cos() * (halo_r - 1.8),
                                        ang.sin() * (halo_r - 1.8),
                                    ),
                            );
                        }
                        halo_p.add(egui::Shape::line(
                            spec_pts,
                            Stroke::new(
                                1.2_f32,
                                Color32::from_rgba_unmultiplied(
                                    255,
                                    255,
                                    255,
                                    (110.0 * halo_alpha) as u8,
                                ),
                            ),
                        ));
                    }

                    for (pos, (action_id, tip)) in items.iter().copied().enumerate() {
                        let rev_idx = n.saturating_sub(1).saturating_sub(pos) as f32;
                        let delay = if n > 1 {
                            (rev_idx / (n - 1) as f32) * 0.22
                        } else {
                            0.0
                        };
                        let raw_a =
                            ((s01 - delay) / (0.55 - delay).max(0.15)).clamp(0.0, 1.0);
                        let item_alpha = raw_a * raw_a * (3.0 - 2.0 * raw_a);
                        if item_alpha <= 0.01 {
                            continue;
                        }

                        let final_cx = icons_left + pos as f32 * (slot_sz + gap) + slot_sz * 0.5;
                        let cur_cx = collapsed_cx + (final_cx - collapsed_cx) * s;
                        let focused =
                            self.modal == ActiveModal::None && self.focus == FocusTarget::Dock(pos);
                        let focus_anim = ctx.animate_bool_with_time(
                            egui::Id::new((anim_salt, "btn_focus", action_id)),
                            focused,
                            0.12,
                        );
                        let lift_y = -focus_anim * 1.4 * s01;
                        let icon_center = Pos2::new(cur_cx, pill_cy + lift_y);

                        {
                            let p = ui.painter();
                            let backing_alpha = 18.0 * item_alpha * (1.0 - focus_anim * 0.85);
                            if backing_alpha > 0.5 {
                                p.circle_filled(
                                    icon_center,
                                    base_r * (0.82 + 0.18 * item_alpha),
                                    Color32::from_rgba_unmultiplied(
                                        255,
                                        255,
                                        255,
                                        backing_alpha as u8,
                                    ),
                                );
                            }

                            let base_icon_color = if action_id == 1 {
                                if self.status.is_vpn_active {
                                    if focused {
                                        Color32::from_rgb(74, 222, 128)
                                    } else {
                                        Color32::from_rgb(52, 211, 153)
                                    }
                                } else if focused {
                                    Color32::from_rgb(252, 138, 138)
                                } else {
                                    Color32::from_rgb(248, 113, 113)
                                }
                            } else if action_id == 7 && !focused {
                                accent
                            } else if action_id == 8 && is_casting_now {
                                Color32::from_rgb(52, 211, 153)
                            } else if focused {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(225, 232, 245)
                            };
                            Self::draw_dock_icon(
                                p,
                                icon_center,
                                action_id,
                                fade_alpha(base_icon_color, item_alpha),
                            );

                            let dot_br = icon_center
                                + Vec2::new(slot_sz * 0.5 - dot_off, slot_sz * 0.5 - dot_off);
                            let dot_tr = icon_center
                                + Vec2::new(slot_sz * 0.5 - dot_off, -slot_sz * 0.5 + dot_off);
                            if action_id == 0 {
                                let dot_c = if self.status.is_connected {
                                    Color32::from_rgb(52, 211, 153)
                                } else {
                                    Color32::from_rgb(248, 113, 113)
                                };
                                p.circle_filled(dot_br, 3.0, fade_alpha(dot_c, item_alpha));
                            } else if action_id == 1 {
                                let dot_c = if self.status.is_vpn_active {
                                    Color32::from_rgb(52, 211, 153)
                                } else {
                                    Color32::from_rgb(248, 113, 113)
                                };
                                p.circle_filled(dot_br, 3.0, fade_alpha(dot_c, item_alpha));
                            } else if action_id == 6 && self.has_update_available() {
                                p.circle_filled(
                                    dot_tr,
                                    3.6,
                                    fade_alpha(Color32::from_rgb(52, 211, 153), item_alpha),
                                );
                            } else if action_id == 8 {
                                let dot_c = if is_casting_now {
                                    Color32::from_rgb(52, 211, 153)
                                } else if self.config.airplay_enabled
                                    || self.cast_env.google_cast_installed
                                {
                                    Color32::from_rgb(56, 189, 248)
                                } else {
                                    Color32::from_rgb(148, 163, 184)
                                };
                                p.circle_filled(dot_br, 3.0, fade_alpha(dot_c, item_alpha));
                            }
                        }

                        if s01 > 0.55 {
                            let slot_rect = Rect::from_center_size(
                                Pos2::new(cur_cx, pill_cy),
                                Vec2::splat(slot_sz),
                            );
                            let resp = ui.interact(
                                slot_rect,
                                egui::Id::new((anim_salt, "slot", action_id)),
                                Sense::click(),
                            );
                            if resp.clicked() {
                                clicked_action = Some((pos, action_id));
                            }
                            resp.on_hover_text(tip);
                        }
                    }
                }

                // 3. Subtle top-rim specular light sweep along the expanded glass pill
                if s01 > 0.35 && !lightweight {
                    let span_start = pill_rect.left() + corner_r as f32;
                    let span_end = pill_rect.right() - corner_r as f32;
                    let span_w = (span_end - span_start).max(1.0);
                    let half_glint = (span_w * 0.16).min(38.0);
                    if span_w > half_glint * 2.2 {
                        let sweep_phase = (t * 0.28).fract();
                        let gx = span_start + sweep_phase * span_w;
                        let gx0 = (gx - half_glint).max(span_start);
                        let gx1 = (gx + half_glint).min(span_end);
                        if gx1 > gx0 + 2.0 {
                            let mid = (gx0 + gx1) * 0.5;
                            let p = ui.painter();
                            let gy = pill_rect.top() + 0.8;
                            let alpha_core = (115.0
                                * s01
                                * ((1.0 - (sweep_phase - 0.5).abs() * 2.0).clamp(0.2, 1.0)))
                                as u8;
                            let glint_col = Color32::from_rgba_unmultiplied(255, 255, 255, alpha_core);
                            let fade_col =
                                Color32::from_rgba_unmultiplied(255, 255, 255, alpha_core / 3);
                            p.line_segment(
                                [Pos2::new(gx0, gy), Pos2::new(mid, gy)],
                                Stroke::new(1.3_f32, fade_col),
                            );
                            p.line_segment(
                                [
                                    Pos2::new(mid - half_glint * 0.35, gy),
                                    Pos2::new(mid + half_glint * 0.35, gy),
                                ],
                                Stroke::new(1.5_f32, glint_col),
                            );
                            p.line_segment(
                                [Pos2::new(mid, gy), Pos2::new(gx1, gy)],
                                Stroke::new(1.3_f32, fade_col),
                            );
                        }
                    }
                }
            });

        if focus_collapsed {
            self.focus = FocusTarget::Dock(self.settings_dock_pos());
            self.focus_changed_at = Instant::now();
        }
        if let Some((pos, action_id)) = clicked_action {
            self.focus = FocusTarget::Dock(pos);
            self.trigger_dock_action(action_id, ctx);
        }
    }

    fn draw_top_left_clock_pill(&mut self, ctx: &egui::Context, y_offset: f32) {
        if !self.config.show_header {
            return;
        }
        let accent = self.config.accent();
        let dock_fill = self.config.dock_fill();
        let show_weather = self.config.show_weather;
        let weather_focused =
            show_weather && self.modal == ActiveModal::None && self.focus == FocusTarget::Weather;
        let time_str = self.cached_time_str.clone();
        let date_short = self.cached_date_short.clone();
        let (w_cond, w_txt) = if show_weather {
            if let Some(w) = &self.weather {
                (w.condition, format!("{} {}", self.fmt_temp(w.temp_c), w.condition))
            } else {
                ("Cloudy", "Weather".to_string())
            }
        } else {
            ("Cloudy", String::new())
        };
        let fill = if weather_focused {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 72)
        } else {
            dock_fill
        };
        let stroke = if weather_focused {
            Stroke::new(1.8_f32, accent)
        } else {
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 48))
        };
        let t_fx = self.start_time.elapsed().as_secs_f32();
        let mut clicked = false;
        egui::Area::new(egui::Id::new("top_left_clock_pill"))
            .anchor(Align2::LEFT_TOP, Vec2::new(28.0, y_offset))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let resp = egui::Frame::NONE
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(&time_str)
                                    .font(FontId::proportional(16.0))
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.label(
                                RichText::new("·")
                                    .font(FontId::proportional(11.0))
                                    .color(Color32::from_rgba_unmultiplied(170, 186, 212, 180)),
                            );
                            ui.label(
                                RichText::new(&date_short)
                                    .font(FontId::proportional(10.5))
                                    .color(Color32::from_rgba_unmultiplied(215, 226, 244, 210)),
                            );
                            if show_weather {
                                ui.label(
                                    RichText::new("·")
                                        .font(FontId::proportional(11.0))
                                        .color(Color32::from_rgba_unmultiplied(170, 186, 212, 180)),
                                );
                                let (wr, _) =
                                    ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                                Self::draw_weather_icon(
                                    ui.painter(),
                                    wr.center(),
                                    w_cond,
                                    0.72,
                                    t_fx,
                                );
                                ui.label(
                                    RichText::new(&w_txt)
                                        .font(FontId::proportional(12.5))
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                            }
                        });
                    })
                    .response
                    .interact(if show_weather { Sense::click() } else { Sense::hover() });
                if show_weather && resp.clicked() {
                    clicked = true;
                }
            });
        if clicked {
            self.focus = FocusTarget::Weather;
            self.open_modal(ActiveModal::Weather);
        }
    }

    fn draw_top_dock(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // Top-left: Compact Time & Date pill anchored cleanly in the top-left corner
        self.draw_top_left_clock_pill(ctx, 14.0);

        // Reserve top space below the top-right dock pill
        ui.add_space(44.0);

        self.draw_top_right_dock_pill(
            ctx,
            "top_dock_capsule",
            "classic_top_dock",
            14.0,
            34.0,
            38.0,
            15.5,
            5.0,
            22,
            10.0,
            6.0,
        );
    }

    fn draw_hero_header(&mut self, ui: &mut Ui) {
        if !self.config.show_header {
            return;
        }
        ui.add_space(12.0);
    }

    fn draw_circular_glass_rim(
        p: &egui::Painter,
        center: Pos2,
        radius: f32,
        focused: bool,
        accent: Color32,
    ) {
        let glass_outer_r = radius + 3.2;
        if focused {
            // Luminous outer liquid-glass border tinted with accent + crisp inner white glass bevel
            p.circle_stroke(center, glass_outer_r, Stroke::new(2.6_f32, accent));
            p.circle_stroke(
                center,
                radius + 0.4,
                Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 158)),
            );
            // Top-left bright specular catchlight arc
            let segs = 14usize;
            for k in 0..segs {
                let f0 = k as f32 / segs as f32;
                let f1 = (k + 1) as f32 / segs as f32;
                let a0 = (-168.0_f32 + f0 * 108.0).to_radians();
                let a1 = (-168.0_f32 + f1 * 108.0).to_radians();
                let mid = (f0 + f1) * 0.5;
                let weight = (mid * std::f32::consts::PI).sin().powf(0.8);
                let alpha = (230.0 * weight) as u8;
                p.line_segment(
                    [
                        center + Vec2::new(a0.cos() * glass_outer_r, a0.sin() * glass_outer_r),
                        center + Vec2::new(a1.cos() * glass_outer_r, a1.sin() * glass_outer_r),
                    ],
                    Stroke::new(1.6_f32, Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
                );
            }
            // Subtle bottom-right counter-reflection arc
            for k in 0..8usize {
                let f0 = k as f32 / 8.0;
                let f1 = (k + 1) as f32 / 8.0;
                let a0 = (22.0_f32 + f0 * 56.0).to_radians();
                let a1 = (22.0_f32 + f1 * 56.0).to_radians();
                let mid = (f0 + f1) * 0.5;
                let alpha = (68.0 * (mid * std::f32::consts::PI).sin()) as u8;
                p.line_segment(
                    [
                        center + Vec2::new(a0.cos() * glass_outer_r, a0.sin() * glass_outer_r),
                        center + Vec2::new(a1.cos() * glass_outer_r, a1.sin() * glass_outer_r),
                    ],
                    Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
                );
            }
        } else {
            // Sleek translucent frosted liquid-glass border ring around each circular icon
            p.circle_stroke(
                center,
                glass_outer_r,
                Stroke::new(1.8_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 118)),
            );
            p.circle_stroke(
                center,
                radius + 0.3,
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 62)),
            );
            // Top-left bright glass specular catchlight
            let segs = 14usize;
            for k in 0..segs {
                let f0 = k as f32 / segs as f32;
                let f1 = (k + 1) as f32 / segs as f32;
                let a0 = (-168.0_f32 + f0 * 108.0).to_radians();
                let a1 = (-168.0_f32 + f1 * 108.0).to_radians();
                let mid = (f0 + f1) * 0.5;
                let weight = (mid * std::f32::consts::PI).sin().powf(0.8);
                let alpha = (218.0 * weight) as u8;
                p.line_segment(
                    [
                        center + Vec2::new(a0.cos() * glass_outer_r, a0.sin() * glass_outer_r),
                        center + Vec2::new(a1.cos() * glass_outer_r, a1.sin() * glass_outer_r),
                    ],
                    Stroke::new(1.6_f32, Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
                );
            }
            // Subtle bottom-right cool ice-blue counter-reflection
            for k in 0..8usize {
                let f0 = k as f32 / 8.0;
                let f1 = (k + 1) as f32 / 8.0;
                let a0 = (20.0_f32 + f0 * 58.0).to_radians();
                let a1 = (20.0_f32 + f1 * 58.0).to_radians();
                let mid = (f0 + f1) * 0.5;
                let alpha = (125.0 * (mid * std::f32::consts::PI).sin()) as u8;
                p.line_segment(
                    [
                        center + Vec2::new(a0.cos() * glass_outer_r, a0.sin() * glass_outer_r),
                        center + Vec2::new(a1.cos() * glass_outer_r, a1.sin() * glass_outer_r),
                    ],
                    Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(200, 228, 255, alpha)),
                );
            }
        }
    }

    fn draw_app_tile(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        app: &TvAppInfo,
        target: FocusTarget,
        tile_w: f32,
        icon_d: f32,
    ) -> (bool, bool) {
        self.request_icon(&app.package_name, ctx);
        let focused = self.modal == ActiveModal::None && self.focus == target;
        let accent = self.config.accent();
        let tile_h = if self.config.show_labels {
            icon_d + 44.0
        } else {
            icon_d + 24.0
        };

        let (rect, resp) = ui.allocate_exact_size(Vec2::new(tile_w, tile_h), Sense::click());
        if focused && self.focus_changed {
            ui.scroll_to_rect(rect.expand(24.0), Some(Align::Center));
            self.focus_changed = false;
        }

        let p = ui.painter();
        let focus_t = ctx.animate_bool_with_time(
            egui::Id::new(("tile_focus", &app.package_name, matches!(target, FocusTarget::Fav(_)))),
            focused,
            0.065,
        );
        let (float_y, breath) = self.resting_focus_motion(focused, focus_t);
        let base_center = Pos2::new(rect.center().x, rect.top() + icon_d * 0.5 + 12.0 - focus_t * 3.0);
        let center = Pos2::new(base_center.x, base_center.y - float_y);
        let radius = icon_d * (0.47 + focus_t * 0.060 + breath * 0.008);

        // Grounded drop shadow so floating icons pop cleanly off any wallpaper
        p.circle_filled(
            base_center + Vec2::new(0.0, 5.0 + focus_t * 2.5),
            radius + 3.0 + breath * 1.6,
            Color32::from_rgba_unmultiplied(0, 0, 0, (105.0 + focus_t * 42.0 - breath * 14.0) as u8),
        );

        // Soft frosted-glass outer bezel cushion around every circular icon
        p.circle_filled(
            center,
            radius + 3.6,
            Color32::from_rgba_unmultiplied(255, 255, 255, if focused { 41 } else { 30 }),
        );

        // Smooth animated focus glow halo + breathing resting aura
        if focus_t > 0.01 {
            if breath > 0.01 {
                p.circle_filled(
                    center,
                    radius + 11.0 + breath * 3.8,
                    Color32::from_rgba_unmultiplied(
                        accent.r(),
                        accent.g(),
                        accent.b(),
                        (breath * 40.0) as u8,
                    ),
                );
            }
            p.circle_filled(
                center,
                radius + 7.0 * focus_t + breath * 1.6,
                Color32::from_rgba_unmultiplied(
                    accent.r(),
                    accent.g(),
                    accent.b(),
                    (focus_t * 78.0 + breath * 22.0) as u8,
                ),
            );
        }
        self.draw_focus_effects(ctx, p, center, radius + 3.0, focused, accent);

        // Circular icon texture or fallback initial
        if let Some(tex) = self.icon_textures.get(&app.package_name) {
            let icon_rect = Rect::from_center_size(center, Vec2::splat(radius * 2.0));
            p.image(
                tex.id(),
                icon_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            p.circle_filled(center, radius, Color32::from_rgb(36, 46, 68));
            let initial = app.label.chars().next().unwrap_or('A').to_uppercase().to_string();
            p.text(
                center,
                Align2::CENTER_CENTER,
                initial,
                FontId::proportional(radius * 0.72),
                Color32::WHITE,
            );
        }

        // Crisp liquid-glass circular border + specular catchlight + resting comet rim
        Self::draw_circular_glass_rim(p, center, radius, focused, accent);
        self.draw_resting_focus_overlay(ctx, p, center, radius + 3.2, focused, focus_t, accent);

        // Label
        if self.config.show_labels {
            let mut label = self.display_label(app);
            if label.chars().count() > 14 {
                label = format!("{}…", label.chars().take(13).collect::<String>());
            }
            let lbl_pos = Pos2::new(rect.center().x, center.y + radius + 16.0);
            let lbl_font = FontId::proportional(if focused { 13.0 } else { 12.0 });
            p.text(
                lbl_pos + Vec2::new(0.0, 1.4),
                Align2::CENTER_CENTER,
                &label,
                lbl_font.clone(),
                Color32::from_rgba_unmultiplied(0, 0, 0, 190),
            );
            p.text(
                lbl_pos,
                Align2::CENTER_CENTER,
                label,
                lbl_font,
                if focused {
                    Color32::WHITE
                } else {
                    Color32::from_rgba_unmultiplied(236, 242, 252, 235)
                },
            );
        }

        let clicked = resp.clicked();
        let right_clicked = resp.secondary_clicked();
        (clicked, right_clicked)
    }

    fn draw_toggle_pill(
        ctx: &egui::Context,
        p: &egui::Painter,
        rect: Rect,
        is_on: bool,
        focused: bool,
        accent: Color32,
        salt: usize,
    ) {
        let anim_t = ctx.animate_bool_with_time(
            egui::Id::new(("settings_toggle_pill", salt)),
            is_on,
            0.12,
        );
        let r = rect.height() * 0.5;
        let track_fill = if is_on {
            Color32::from_rgba_unmultiplied(
                accent.r(),
                accent.g(),
                accent.b(),
                if focused { 235 } else { 185 },
            )
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, if focused { 52 } else { 32 })
        };
        p.rect_filled(rect, CornerRadius::same(r as u8), track_fill);
        p.rect_stroke(
            rect,
            CornerRadius::same(r as u8),
            if focused {
                Stroke::new(1.3_f32, Color32::WHITE)
            } else if is_on {
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 75))
            } else {
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 42))
            },
            egui::StrokeKind::Inside,
        );
        let pad = 3.0_f32;
        let thumb_r = r - pad;
        let x0 = rect.left() + r;
        let x1 = rect.right() - r;
        let cx = x0 + (x1 - x0) * anim_t;
        let cy = rect.center().y;
        p.circle_filled(
            Pos2::new(cx, cy + 0.8),
            thumb_r,
            Color32::from_rgba_unmultiplied(0, 0, 0, 75),
        );
        p.circle_filled(Pos2::new(cx, cy), thumb_r, Color32::WHITE);
    }

    fn draw_settings_live_preview(
        &self,
        _ctx: &egui::Context,
        p: &egui::Painter,
        rect: Rect,
        tab: usize,
        row_idx: usize,
        visible_count: usize,
    ) {
        let accent = self.config.accent();
        let accent2 = self.config.accent2();
        let [tr, tg, tb] = self.config.astryx_theme.surface_tint();
        let time_str = if self.cached_time_str.is_empty() {
            "21:42"
        } else {
            self.cached_time_str.as_str()
        };
        let date_short = if self.cached_date_short.is_empty() {
            "Thu 27 Nov"
        } else {
            self.cached_date_short.as_str()
        };
        let city_short = self
            .config
            .weather_city
            .split('·')
            .next()
            .unwrap_or("London")
            .trim();
        let temp_str = self
            .weather
            .as_ref()
            .map(|w| format!("{} · {}", self.fmt_temp(w.temp_c), w.condition))
            .unwrap_or_else(|| "14°C · Clear".to_string());

        // Base canvas fill + soft subtle corner frame
        p.rect_filled(
            rect,
            CornerRadius::same(13),
            Color32::from_rgba_unmultiplied(
                tr.saturating_sub(4),
                tg.saturating_sub(4),
                tb.saturating_sub(2),
                240,
            ),
        );

        // Smooth GPU-interpolated radial gradient glow (triangle fan: zero concentric ring banding at 4K)
        let soft_glow = |center: Pos2, max_r: f32, col: Color32, peak_alpha: u8| {
            let mut mesh = egui::Mesh::default();
            let center_c = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), peak_alpha);
            let edge_c = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 0);
            mesh.colored_vertex(center, center_c);
            let segs = 24usize;
            for i in 0..segs {
                let a = (i as f32 / segs as f32) * std::f32::consts::TAU;
                mesh.colored_vertex(
                    center + Vec2::new(a.cos() * max_r, a.sin() * max_r),
                    edge_c,
                );
            }
            for i in 0..segs {
                let next = (i + 1) % segs;
                mesh.add_triangle(0, (1 + i) as u32, (1 + next) as u32);
            }
            p.add(egui::Shape::mesh(mesh));
        };

        // ---------------------------------------------------------------------
        // MODE A: Live Screensaver Style Preview (Appearance rows 2 & 3)
        // ---------------------------------------------------------------------
        if tab == 0 && (row_idx == 2 || row_idx == 3) {
            // Silky GPU radial ambient glow
            soft_glow(
                Pos2::new(rect.left() + rect.width() * 0.22, rect.top() + 34.0),
                86.0,
                accent,
                56,
            );
            soft_glow(
                Pos2::new(rect.right() - rect.width() * 0.22, rect.bottom() - 28.0),
                82.0,
                accent2,
                50,
            );

            let c = Pos2::new(rect.center().x, rect.center().y - 8.0);
            match self.config.screensaver_style {
                ScreensaverStyle::Astrolabe => {
                    let r = 46.0_f32;
                    p.circle_filled(c, r, Color32::from_rgba_unmultiplied(12, 18, 34, 210));
                    p.circle_stroke(c, r, Stroke::new(1.8_f32, accent));
                    for i in 0..12 {
                        let a = (i as f32) * std::f32::consts::TAU / 12.0 - std::f32::consts::FRAC_PI_2;
                        p.line_segment(
                            [
                                Pos2::new(c.x + a.cos() * (r - 6.0), c.y + a.sin() * (r - 6.0)),
                                Pos2::new(c.x + a.cos() * (r - 2.0), c.y + a.sin() * (r - 2.0)),
                            ],
                            Stroke::new(1.2_f32, if i % 3 == 0 { accent } else { Color32::from_rgba_unmultiplied(230, 240, 255, 160) }),
                        );
                    }
                    p.line_segment([c, c + Vec2::new(-16.0, -14.0)], Stroke::new(2.2_f32, Color32::WHITE));
                    p.line_segment([c, c + Vec2::new(22.0, -18.0)], Stroke::new(1.5_f32, accent));
                    p.text(
                        c + Vec2::new(0.0, 22.0),
                        Align2::CENTER_CENTER,
                        &time_str[..time_str.len().min(5)],
                        FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                }
                ScreensaverStyle::FlipClock => {
                    let parts: Vec<&str> = time_str.split(':').collect();
                    let h_txt = parts.first().copied().unwrap_or("21");
                    let m_txt = parts.get(1).copied().unwrap_or("42");
                    for (idx, txt) in [h_txt, m_txt].iter().enumerate() {
                        let cx = c.x + if idx == 0 { -34.0 } else { 34.0 };
                        let card = Rect::from_center_size(Pos2::new(cx, c.y - 4.0), Vec2::new(56.0, 62.0));
                        p.rect_filled(card, CornerRadius::same(10), Color32::from_rgba_unmultiplied(18, 26, 44, 224));
                        p.rect_stroke(card, CornerRadius::same(10), Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 72)), egui::StrokeKind::Inside);
                        p.text(card.center(), Align2::CENTER_CENTER, *txt, FontId::proportional(26.0), Color32::WHITE);
                        p.line_segment(
                            [Pos2::new(card.left(), card.center().y), Pos2::new(card.right(), card.center().y)],
                            Stroke::new(1.6_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 185)),
                        );
                    }
                    p.text(
                        c + Vec2::new(0.0, 38.0),
                        Align2::CENTER_CENTER,
                        format!("{date_short} · {temp_str}"),
                        FontId::proportional(9.5),
                        accent,
                    );
                }
                ScreensaverStyle::Orrery => {
                    for (rx, ry, col) in [(76.0_f32, 42.0_f32, accent2), (56.0_f32, 32.0_f32, accent)] {
                        let mut pts = Vec::with_capacity(37);
                        for i in 0..=36 {
                            let a = (i as f32) * std::f32::consts::TAU / 36.0;
                            pts.push(Pos2::new(c.x + a.cos() * rx, c.y + a.sin() * ry));
                        }
                        p.add(egui::Shape::line(pts, Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 120))));
                    }
                    p.circle_filled(c, 28.0, Color32::from_rgba_unmultiplied(14, 20, 38, 225));
                    p.circle_stroke(c, 28.0, Stroke::new(1.5_f32, accent));
                    p.text(c, Align2::CENTER_CENTER, &time_str[..time_str.len().min(5)], FontId::proportional(15.0), Color32::WHITE);
                }
                ScreensaverStyle::TelemetryHud => {
                    let card = Rect::from_center_size(c, Vec2::new(244.0, 74.0));
                    p.rect_filled(card, CornerRadius::same(10), Color32::from_rgba_unmultiplied(8, 13, 26, 210));
                    p.rect_stroke(card, CornerRadius::same(10), Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 165)), egui::StrokeKind::Inside);
                    p.text(Pos2::new(card.left() + 34.0, c.y), Align2::CENTER_CENTER, &temp_str, FontId::proportional(11.5), accent);
                    p.text(c + Vec2::new(0.0, -6.0), Align2::CENTER_CENTER, time_str, FontId::proportional(20.0), Color32::WHITE);
                    p.rect_filled(Rect::from_center_size(c + Vec2::new(0.0, 14.0), Vec2::new(92.0, 3.5)), CornerRadius::same(2), accent);
                    p.text(Pos2::new(card.right() - 32.0, c.y), Align2::CENTER_CENTER, "HUD", FontId::proportional(10.0), accent2);
                }
                ScreensaverStyle::GlassBento => {
                    let r1 = Rect::from_min_size(Pos2::new(c.x - 90.0, c.y - 38.0), Vec2::new(104.0, 40.0));
                    let r2 = Rect::from_min_size(Pos2::new(c.x + 20.0, c.y - 38.0), Vec2::new(70.0, 40.0));
                    let r3 = Rect::from_min_size(Pos2::new(c.x - 90.0, c.y + 8.0), Vec2::new(82.0, 30.0));
                    let r4 = Rect::from_min_size(Pos2::new(c.x - 2.0, c.y + 8.0), Vec2::new(92.0, 30.0));
                    for (r, col) in [(r1, Color32::WHITE), (r2, accent), (r3, Color32::from_rgb(190, 210, 240)), (r4, accent2)] {
                        p.rect_filled(r, CornerRadius::same(8), Color32::from_rgba_unmultiplied(16, 24, 42, 212));
                        p.rect_stroke(r, CornerRadius::same(8), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 110)), egui::StrokeKind::Inside);
                    }
                    p.text(r1.center(), Align2::CENTER_CENTER, &time_str[..time_str.len().min(5)], FontId::proportional(17.0), Color32::WHITE);
                    p.text(r2.center(), Align2::CENTER_CENTER, &temp_str, FontId::proportional(13.0), accent);
                    p.text(r3.center(), Align2::CENTER_CENTER, "CAL", FontId::proportional(9.5), Color32::from_rgb(200, 216, 240));
                    p.text(r4.center(), Align2::CENTER_CENTER, "DAY ARC", FontId::proportional(9.5), accent2);
                }
            }

            // Bottom 5-style indicator dots + idle timer badge
            let active_idx = match self.config.screensaver_style {
                ScreensaverStyle::Astrolabe => 0,
                ScreensaverStyle::FlipClock => 1,
                ScreensaverStyle::Orrery => 2,
                ScreensaverStyle::TelemetryHud => 3,
                ScreensaverStyle::GlassBento => 4,
            };
            for i in 0..5usize {
                let x = rect.center().x + (i as f32 - 2.0) * 14.0;
                let y = rect.bottom() - 12.0;
                p.circle_filled(
                    Pos2::new(x, y),
                    if i == active_idx { 3.5 } else { 2.2 },
                    if i == active_idx {
                        accent
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 65)
                    },
                );
            }
            let idle_txt = match self.config.ambient_timeout_secs {
                0 => "Timer: OFF",
                60 => "Idle: 1 min",
                180 => "Idle: 3 min",
                _ => "Idle: 5 min",
            };
            p.text(
                Pos2::new(rect.right() - 10.0, rect.bottom() - 12.0),
                Align2::RIGHT_CENTER,
                idle_txt,
                FontId::proportional(9.5),
                Color32::from_rgb(168, 184, 210),
            );
        }
        // ---------------------------------------------------------------------
        // MODE B: Live Miniature TV Home Screen Preview (Appearance + Weather/HUD)
        // ---------------------------------------------------------------------
        else if tab == 0 || tab == 1 {
            // Soft theme glow blobs (hidden in Lightweight Mode so toggle visibly responds!)
            if !self.config.lightweight_mode {
                soft_glow(
                    Pos2::new(rect.left() + 56.0, rect.top() + 34.0),
                    78.0,
                    accent,
                    42,
                );
                soft_glow(
                    Pos2::new(rect.right() - 52.0, rect.bottom() - 34.0),
                    72.0,
                    accent2,
                    36,
                );
            }

            // Top-left Clock & Weather Header
            if self.config.show_header {
                p.text(
                    Pos2::new(rect.left() + 14.0, rect.top() + 20.0),
                    Align2::LEFT_CENTER,
                    time_str,
                    FontId::proportional(21.0),
                    Color32::WHITE,
                );
                let sub_line = if self.config.show_weather {
                    format!("{date_short} · {city_short} {temp_str}")
                } else {
                    date_short.to_string()
                };
                p.text(
                    Pos2::new(rect.left() + 14.0, rect.top() + 37.0),
                    Align2::LEFT_CENTER,
                    sub_line,
                    FontId::proportional(8.8),
                    Color32::from_rgb(200, 214, 236),
                );
            } else {
                p.text(
                    Pos2::new(rect.left() + 14.0, rect.top() + 18.0),
                    Align2::LEFT_CENTER,
                    "Header Hidden",
                    FontId::proportional(9.0),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 72),
                );
            }

            // Live Status Pill
            if self.config.show_status_pill {
                let sp = Rect::from_min_size(
                    Pos2::new(rect.left() + 14.0, rect.top() + 47.0),
                    Vec2::new(112.0, 14.0),
                );
                p.rect_filled(sp, CornerRadius::same(7), Color32::from_rgba_unmultiplied(0, 0, 0, 96));
                p.rect_stroke(
                    sp,
                    CornerRadius::same(7),
                    Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
                    egui::StrokeKind::Inside,
                );
                p.circle_filled(
                    Pos2::new(sp.left() + 7.0, sp.center().y),
                    2.6,
                    if self.status.is_connected {
                        Color32::from_rgb(52, 211, 153)
                    } else {
                        Color32::from_rgb(248, 113, 113)
                    },
                );
                p.text(
                    Pos2::new(sp.left() + 14.0, sp.center().y),
                    Align2::LEFT_CENTER,
                    format!(
                        "Wi-Fi · VPN {}",
                        if self.status.is_vpn_active { "ON" } else { "OFF" }
                    ),
                    FontId::proportional(8.0),
                    Color32::from_rgb(218, 228, 246),
                );
            }

            // Optional Performance HUD badge
            if self.config.show_fps_meter {
                let hud = Rect::from_center_size(
                    Pos2::new(rect.center().x + 8.0, rect.top() + 16.0),
                    Vec2::new(54.0, 14.0),
                );
                p.rect_filled(hud, CornerRadius::same(5), Color32::from_rgba_unmultiplied(6, 12, 20, 185));
                p.rect_stroke(
                    hud,
                    CornerRadius::same(5),
                    Stroke::new(0.8_f32, Color32::from_rgb(52, 211, 153)),
                    egui::StrokeKind::Inside,
                );
                p.text(
                    hud.center(),
                    Align2::CENTER_CENTER,
                    format!(
                        "{:.0}Hz{}",
                        self.display_hz,
                        if self.config.allow_vrr && self.vrr_supported {
                            " VRR"
                        } else {
                            ""
                        }
                    ),
                    FontId::proportional(8.0),
                    Color32::from_rgb(52, 211, 153),
                );
            }

            // Top-right mini dock pill
            let dock_w = 56.0;
            let dock_r = Rect::from_min_size(
                Pos2::new(rect.right() - dock_w - 12.0, rect.top() + 12.0),
                Vec2::new(dock_w, 18.0),
            );
            p.rect_filled(
                dock_r,
                CornerRadius::same(9),
                Color32::from_rgba_unmultiplied(0, 0, 0, 108),
            );
            p.rect_stroke(
                dock_r,
                CornerRadius::same(9),
                Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 34)),
                egui::StrokeKind::Inside,
            );
            let mut dx = dock_r.left() + 11.0;
            p.circle_filled(Pos2::new(dx, dock_r.center().y), 3.0, Color32::from_rgb(52, 211, 153));
            dx += 13.0;
            p.circle_filled(Pos2::new(dx, dock_r.center().y), 3.0, Color32::from_rgb(186, 202, 228));
            p.circle_filled(Pos2::new(dock_r.right() - 11.0, dock_r.center().y), 4.0, accent);

            let tile_colors = [
                Color32::from_rgb(225, 29, 72),
                Color32::from_rgb(124, 58, 237),
                Color32::from_rgb(234, 88, 12),
                Color32::from_rgb(16, 185, 129),
                Color32::from_rgb(14, 165, 233),
                Color32::from_rgb(217, 70, 239),
                Color32::from_rgb(245, 158, 11),
                Color32::from_rgb(59, 130, 246),
            ];

            // Home layout preview: Zenith Horizon Dock vs Classic Grid
            match self.config.layout_style {
                LayoutStyle::Zenith => {
                    if self.config.show_now_playing {
                        let np = Rect::from_min_size(
                            Pos2::new(rect.left() + 14.0, rect.bottom() - 26.0),
                            Vec2::new(138.0, 15.0),
                        );
                        p.rect_filled(np, CornerRadius::same(6), Color32::from_rgba_unmultiplied(0, 0, 0, 112));
                        p.circle_filled(
                            Pos2::new(np.left() + 8.0, np.center().y),
                            2.8,
                            Color32::from_rgb(52, 211, 153),
                        );
                        p.text(
                            Pos2::new(np.left() + 16.0, np.center().y),
                            Align2::LEFT_CENTER,
                            "Now Playing · Media",
                            FontId::proportional(8.0),
                            Color32::from_rgb(220, 230, 246),
                        );
                    }
                    let (diam, gap) = match self.config.icon_size {
                        IconSize::Compact => (24.0_f32, 10.0_f32),
                        IconSize::Standard => (29.0_f32, 11.0_f32),
                        IconSize::Large => (34.0_f32, 12.0_f32),
                    };
                    let count = 5usize;
                    let total_w = count as f32 * diam + (count - 1) as f32 * gap;
                    let start_x = rect.center().x - total_w * 0.5 + diam * 0.5;
                    let cy = rect.center().y + 10.0;
                    for i in 0..count {
                        let c = Pos2::new(start_x + i as f32 * (diam + gap), cy);
                        let r = diam * 0.5;
                        p.circle_filled(c, r, tile_colors[i]);
                        p.circle_stroke(
                            c,
                            r + 1.8,
                            if i == 0 {
                                Stroke::new(1.8_f32, accent)
                            } else {
                                Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 130))
                            },
                        );
                        if self.config.show_labels {
                            p.rect_filled(
                                Rect::from_center_size(
                                    Pos2::new(c.x, c.y + r + 7.0),
                                    Vec2::new(diam * 0.75, 2.8),
                                ),
                                CornerRadius::same(1),
                                Color32::from_rgba_unmultiplied(255, 255, 255, 165),
                            );
                        }
                    }
                }
                LayoutStyle::Classic => {
                    let (tw, th, gx, gy) = match self.config.icon_size {
                        IconSize::Compact => (46.0_f32, 22.0_f32, 9.0_f32, 13.0_f32),
                        IconSize::Standard => (56.0_f32, 26.0_f32, 10.0_f32, 14.0_f32),
                        IconSize::Large => (64.0_f32, 30.0_f32, 10.0_f32, 14.0_f32),
                    };
                    let cols = 4usize;
                    let total_w = cols as f32 * tw + (cols - 1) as f32 * gx;
                    let start_x = rect.center().x - total_w * 0.5;
                    let start_y = rect.top() + 72.0;
                    for r_i in 0..2usize {
                        for c_i in 0..cols {
                            let idx = r_i * cols + c_i;
                            let tr_rect = Rect::from_min_size(
                                Pos2::new(start_x + c_i as f32 * (tw + gx), start_y + r_i as f32 * (th + gy)),
                                Vec2::new(tw, th),
                            );
                            p.rect_filled(tr_rect, CornerRadius::same(6), tile_colors[idx % tile_colors.len()]);
                            if idx == 0 {
                                p.rect_stroke(
                                    tr_rect.expand(1.2),
                                    CornerRadius::same(7),
                                    Stroke::new(1.8_f32, accent),
                                    egui::StrokeKind::Outside,
                                );
                            }
                            if self.config.show_labels {
                                p.rect_filled(
                                    Rect::from_center_size(
                                        Pos2::new(tr_rect.center().x, tr_rect.bottom() + 4.5),
                                        Vec2::new(tw * 0.58, 2.6),
                                    ),
                                    CornerRadius::same(1),
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 155),
                                );
                            }
                        }
                    }
                }
            }

            // Night dimming veil preview when Auto Night Dimming is focused & ON
            if self.config.auto_night_dim && tab == 0 && row_idx == 7 {
                p.rect_filled(rect, CornerRadius::same(13), Color32::from_rgba_unmultiplied(4, 6, 14, 72));
                p.text(
                    Pos2::new(rect.right() - 10.0, rect.bottom() - 10.0),
                    Align2::RIGHT_CENTER,
                    "Night Dimming Active",
                    FontId::proportional(9.0),
                    Color32::from_rgb(192, 132, 252),
                );
            } else {
                p.text(
                    Pos2::new(rect.right() - 10.0, rect.bottom() - 8.0),
                    Align2::RIGHT_CENTER,
                    format!(
                        "{} · {}",
                        self.config.astryx_theme.label().replace("Manticore ", ""),
                        self.config.weather_scene.label()
                    ),
                    FontId::proportional(8.5),
                    Color32::from_rgba_unmultiplied(210, 224, 246, 175),
                );
            }
        }
        // ---------------------------------------------------------------------
        // MODE D: Live TV Telemetry & Health Card (Apps & System Tabs)
        // ---------------------------------------------------------------------
        else {
            let pad = 14.0_f32;
            // Device header
            p.text(
                Pos2::new(rect.left() + pad, rect.top() + 20.0),
                Align2::LEFT_CENTER,
                format!(
                    "{} · Android {} · {:.0}Hz{}",
                    self.status.device_model,
                    self.status.android_version,
                    self.display_hz,
                    if self.config.allow_vrr && self.vrr_supported {
                        " VRR"
                    } else {
                        ""
                    }
                ),
                FontId::proportional(11.5),
                Color32::WHITE,
            );
            let vpn_c = if self.status.is_vpn_active {
                Color32::from_rgb(52, 211, 153)
            } else {
                Color32::from_rgb(148, 163, 184)
            };
            let vpn_pill = Rect::from_min_size(
                Pos2::new(rect.right() - pad - 56.0, rect.top() + 11.0),
                Vec2::new(56.0, 17.0),
            );
            p.rect_filled(
                vpn_pill,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(vpn_c.r(), vpn_c.g(), vpn_c.b(), 34),
            );
            p.text(
                vpn_pill.center(),
                Align2::CENTER_CENTER,
                if self.status.is_vpn_active { "VPN ON" } else { "VPN OFF" },
                FontId::proportional(8.8),
                vpn_c,
            );

            // RAM progress bar
            let ram_y = rect.top() + 48.0;
            let ram_used = (self.status.ram_total_mb - self.status.ram_free_mb).max(0) as f32
                / (self.status.ram_total_mb.max(1) as f32);
            p.text(
                Pos2::new(rect.left() + pad, ram_y),
                Align2::LEFT_CENTER,
                "MEMORY (RAM)",
                FontId::proportional(9.5),
                Color32::from_rgb(156, 174, 202),
            );
            p.text(
                Pos2::new(rect.right() - pad, ram_y),
                Align2::RIGHT_CENTER,
                format!("{} / {} MB free", self.status.ram_free_mb, self.status.ram_total_mb),
                FontId::proportional(10.5),
                Color32::WHITE,
            );
            let bar_w = rect.width() - pad * 2.0;
            let ram_bar = Rect::from_min_size(Pos2::new(rect.left() + pad, ram_y + 10.0), Vec2::new(bar_w, 6.0));
            p.rect_filled(ram_bar, CornerRadius::same(3), Color32::from_rgba_unmultiplied(255, 255, 255, 24));
            let mut ram_fill = ram_bar;
            ram_fill.set_width((bar_w * ram_used.clamp(0.06, 1.0)).max(6.0));
            p.rect_filled(ram_fill, CornerRadius::same(3), accent);

            // Storage progress bar
            let sto_y = rect.top() + 86.0;
            let sto_used = ((self.status.storage_total_gb - self.status.storage_free_gb).max(0.0)
                / self.status.storage_total_gb.max(0.1)) as f32;
            p.text(
                Pos2::new(rect.left() + pad, sto_y),
                Align2::LEFT_CENTER,
                "STORAGE",
                FontId::proportional(9.5),
                Color32::from_rgb(156, 174, 202),
            );
            p.text(
                Pos2::new(rect.right() - pad, sto_y),
                Align2::RIGHT_CENTER,
                format!(
                    "{:.1} / {:.1} GB free",
                    self.status.storage_free_gb, self.status.storage_total_gb
                ),
                FontId::proportional(10.5),
                Color32::WHITE,
            );
            let sto_bar = Rect::from_min_size(Pos2::new(rect.left() + pad, sto_y + 10.0), Vec2::new(bar_w, 6.0));
            p.rect_filled(sto_bar, CornerRadius::same(3), Color32::from_rgba_unmultiplied(255, 255, 255, 24));
            let mut sto_fill = sto_bar;
            sto_fill.set_width((bar_w * sto_used.clamp(0.06, 1.0)).max(6.0));
            p.rect_filled(sto_fill, CornerRadius::same(3), Color32::from_rgb(52, 211, 153));

            // Bottom 3 stat pills
            let pill_y = rect.bottom() - 40.0;
            let pill_gap = 8.0_f32;
            let pill_w = (bar_w - pill_gap * 2.0) / 3.0;
            let stats = [
                ("APPS", format!("{} visible", visible_count)),
                ("COMPANION", format!(":{WEB_COMPANION_PORT}")),
                ("VERSION", format!("v{}", self.app_version)),
            ];
            for (i, (k, v)) in stats.iter().enumerate() {
                let pr = Rect::from_min_size(
                    Pos2::new(rect.left() + pad + i as f32 * (pill_w + pill_gap), pill_y),
                    Vec2::new(pill_w, 30.0),
                );
                p.rect_filled(pr, CornerRadius::same(8), Color32::from_rgba_unmultiplied(255, 255, 255, 13));
                p.text(
                    Pos2::new(pr.center().x, pr.top() + 9.0),
                    Align2::CENTER_CENTER,
                    *k,
                    FontId::proportional(8.0),
                    Color32::from_rgb(152, 170, 198),
                );
                p.text(
                    Pos2::new(pr.center().x, pr.bottom() - 9.0),
                    Align2::CENTER_CENTER,
                    v,
                    FontId::proportional(10.5),
                    Color32::WHITE,
                );
            }
        }

        // Outer crisp glass rim
        p.rect_stroke(
            rect,
            CornerRadius::same(13),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 30)),
            egui::StrokeKind::Inside,
        );
    }

    fn draw_modal_shell(
        &mut self,
        ctx: &egui::Context,
        title: &str,
        width: f32,
        height: f32,
        body: impl FnOnce(&mut Self, &mut Ui, &egui::Context),
    ) {
        // Handle Android TV remote BACK button (KEYCODE_BACK) and keyboard Escape/Backspace
        let is_text_modal = matches!(self.modal, ActiveModal::Search | ActiveModal::RenameApp(_));
        let jni_back = bridge::take_back_pressed();
        let key_back = ctx.input(|i| i.key_pressed(Key::Escape))
            || (!is_text_modal && ctx.input(|i| i.key_pressed(Key::Backspace)));
        if (jni_back || key_back) && self.last_back_handled.elapsed() > Duration::from_millis(260) {
            self.last_back_handled = Instant::now();
            self.close_modal_step();
            return;
        }

        let screen = ctx.screen_rect();
        let dim = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("modal_scrim"),
        ));
        dim.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(4, 6, 14, 150));

        let fill = self.config.modal_fill();
        let accent = self.config.accent();
        let pop_scale = if self.config.modal_pop_in && !self.config.lightweight_mode {
            let el = self.modal_opened_at.elapsed().as_secs_f32();
            if el < 0.085 {
                ctx.request_repaint();
                let frac = (el / 0.085).clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - frac).powi(3);
                0.93 + 0.07 * ease
            } else {
                1.0
            }
        } else {
            1.0
        };
        let w = (width * pop_scale).min(screen.width() - 48.0);
        let h = (height * pop_scale).min(screen.height() - 48.0);

        egui::Area::new(egui::Id::new("active_modal"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(fill)
                    .stroke(Stroke::new(
                        1.5_f32,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 52),
                    ))
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(egui::Margin::same(20))
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.set_max_height(h);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(title)
                                    .font(FontId::proportional(20.0))
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                let close_focused = self.modal_close_focused;
                                let (cr, resp) =
                                    ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
                                let p = ui.painter();
                                let c = cr.center();
                                p.circle_filled(
                                    c,
                                    13.5,
                                    if close_focused {
                                        accent
                                    } else {
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 22)
                                    },
                                );
                                p.circle_stroke(
                                    c,
                                    13.5,
                                    if close_focused {
                                        Stroke::new(2.0_f32, Color32::WHITE)
                                    } else {
                                        Stroke::new(1.0_f32, accent)
                                    },
                                );
                                let x_s = Stroke::new(2.0_f32, Color32::WHITE);
                                p.line_segment(
                                    [c + Vec2::new(-4.5, -4.5), c + Vec2::new(4.5, 4.5)],
                                    x_s,
                                );
                                p.line_segment(
                                    [c + Vec2::new(4.5, -4.5), c + Vec2::new(-4.5, 4.5)],
                                    x_s,
                                );
                                if resp.clicked() {
                                    self.close_modal_step();
                                }
                            });
                        });
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(10.0);

                        ScrollArea::vertical().show(ui, |ui| {
                            body(self, ui, ctx);
                        });
                    });
            });
    }

    fn modal_btn(
        ui: &mut Ui,
        label: &str,
        selected: bool,
        focused: bool,
        accent: Color32,
    ) -> bool {
        let fill = if focused {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 85)
        } else if selected {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 40)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 18)
        };
        let stroke = if focused {
            Stroke::new(2.0_f32, accent)
        } else if selected {
            Stroke::new(1.2_f32, accent)
        } else {
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 32))
        };
        ui.add(
            egui::Button::new(
                RichText::new(label)
                    .font(FontId::proportional(13.0))
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(10))
            .min_size(Vec2::new(72.0, 32.0)),
        )
        .clicked()
    }

    fn render_modals(&mut self, ctx: &egui::Context, visible: &[TvAppInfo]) {
        // Prevent the Enter/OK press (or held auto-repeat from Hold-OK!) that opened a modal
        // from immediately activating item 0 inside the modal until the user lifts their thumb off OK.
        let (select_down, select_repeat) = ctx.input(|i| {
            let down = i.key_down(Key::Enter) || i.key_down(Key::Space);
            let rep = i.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key {
                        key: Key::Enter | Key::Space,
                        pressed: true,
                        repeat: true,
                        ..
                    }
                )
            });
            (down, rep)
        });
        let mut allow_keys = !self.modal_just_opened && !self.modal_wait_key_release && !select_repeat;
        if self.modal_wait_key_release && !select_down {
            self.modal_wait_key_release = false;
        }
        self.modal_just_opened = false;

        // If D-Pad focus is on the top-right "✕ Close" button, handle OK / Down cleanly here
        if self.modal_close_focused && allow_keys {
            let (ok, down) = ctx.input(|i| {
                (
                    i.key_pressed(Key::Enter) || i.key_pressed(Key::Space),
                    i.key_pressed(Key::ArrowDown),
                )
            });
            if ok {
                self.close_modal_step();
                return;
            }
            if down {
                self.modal_close_focused = false;
            }
            allow_keys = false;
        }

        match self.modal.clone() {
            ActiveModal::None => {}
            ActiveModal::Welcome => {
                // Focus 0..4 = 2x2 Quick-Setup Cards, Focus 4 = "Start Astryx Launcher" CTA button
                let mut activate = false;
                if allow_keys {
                    ctx.input(|i| {
                        let up = i.key_pressed(Key::ArrowUp);
                        let down = i.key_pressed(Key::ArrowDown);
                        let left = i.key_pressed(Key::ArrowLeft);
                        let right = i.key_pressed(Key::ArrowRight);
                        let ok = i.key_pressed(Key::Enter) || i.key_pressed(Key::Space);

                        match self.modal_focus {
                            0 => {
                                if right { self.modal_focus = 1; }
                                else if down { self.modal_focus = 2; }
                                else if up { self.modal_close_focused = true; }
                            }
                            1 => {
                                if left { self.modal_focus = 0; }
                                else if down { self.modal_focus = 3; }
                                else if up { self.modal_close_focused = true; }
                            }
                            2 => {
                                if right { self.modal_focus = 3; }
                                else if up { self.modal_focus = 0; }
                                else if down { self.modal_focus = 4; }
                            }
                            3 => {
                                if left { self.modal_focus = 2; }
                                else if up { self.modal_focus = 1; }
                                else if down { self.modal_focus = 4; }
                            }
                            _ => {
                                if up { self.modal_focus = 2; }
                            }
                        }
                        if ok {
                            activate = true;
                        }
                    });
                }

                let apply_welcome_card = |this: &mut Self, idx: usize, ctx: &egui::Context| match idx {
                    0 => {
                        this.config.layout_style = match this.config.layout_style {
                            LayoutStyle::Zenith => LayoutStyle::Classic,
                            LayoutStyle::Classic => LayoutStyle::Zenith,
                        };
                        this.save_config();
                    }
                    1 => {
                        let len = WeatherScene::ALL.len();
                        let cur = WeatherScene::ALL
                            .iter()
                            .position(|s| *s == this.config.weather_scene)
                            .unwrap_or(0);
                        this.config.weather_scene = WeatherScene::ALL[(cur + 1) % len];
                        this.save_config();
                        this.ensure_wallpaper(ctx.clone());
                    }
                    2 => {
                        let len = FocusAnimStyle::ALL.len();
                        let cur = FocusAnimStyle::ALL
                            .iter()
                            .position(|a| *a == this.config.focus_anim)
                            .unwrap_or(0);
                        this.config.focus_anim = FocusAnimStyle::ALL[(cur + 1) % len];
                        this.save_config();
                    }
                    3 => {
                        this.config.accent_idx = (this.config.accent_idx + 1) % ACCENT_PRESETS.len();
                        this.save_config();
                    }
                    _ => {
                        this.config.onboarding_done = true;
                        this.save_config();
                        this.modal = ActiveModal::None;
                        this.show_toast("Welcome to Manticore Rust Launcher!");
                    }
                };

                if activate {
                    apply_welcome_card(self, self.modal_focus, ctx);
                    if self.modal == ActiveModal::None {
                        return;
                    }
                }

                self.draw_modal_shell(
                    ctx,
                    "Welcome to Manticore Rust Launcher",
                    820.0,
                    475.0,
                    |this, ui, ctx| {
                        let accent = this.config.accent();
                        let accent_name =
                            ACCENT_PRESETS[this.config.accent_idx % ACCENT_PRESETS.len()].0;

                        // Hero Emblem & Tagline
                        ui.horizontal(|ui| {
                            let (star_r, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
                            let p = ui.painter();
                            let c = star_r.center();
                            p.circle_filled(
                                c,
                                22.0,
                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 45),
                            );
                            p.circle_stroke(c, 22.0, Stroke::new(1.8_f32, accent));
                            // Crisp 4-point Astryx star
                            let mut pts = Vec::new();
                            for k in 0..8 {
                                let r = if k % 2 == 0 { 14.0 } else { 4.2 };
                                let a = -std::f32::consts::FRAC_PI_2 + k as f32 * std::f32::consts::FRAC_PI_4;
                                pts.push(c + Vec2::new(a.cos() * r, a.sin() * r));
                            }
                            p.add(egui::Shape::convex_polygon(pts, Color32::WHITE, Stroke::NONE));

                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Pure Native Rust  ·  4K 60fps OpenGL ES  ·  London UK")
                                        .font(FontId::proportional(13.0))
                                        .strong()
                                        .color(accent),
                                );
                                ui.label(
                                    RichText::new("Your launcher is pre-configured with Zenith Horizon, Cinema Ribbon Settings, and Live 1km UK Satellite. Customize below or press OK to start.")
                                        .font(FontId::proportional(12.5))
                                        .color(Color32::from_rgb(215, 226, 244)),
                                );
                            });
                        });

                        ui.add_space(14.0);

                        // 2x2 Interactive Quick-Setup Cards
                        let cards: [(&str, &str, String, usize); 4] = [
                            ("Home Layout", "Switch Zenith dock or Classic grid", this.config.layout_style.label().to_string(), 0),
                            ("Live Wallpaper", "1km UK Satellite, Space Earth, or Live Sky", this.config.weather_scene.label().to_string(), 1),
                            ("60fps Animation", "Kinetic Ripple, Magnetic Wave, Glow, Halo", this.config.focus_anim.label().to_string(), 3),
                            ("Accent Color", "Glow & highlight theme tint", accent_name.to_string(), 2),
                        ];

                        let mut clicked: Option<usize> = None;
                        for row_i in 0..2 {
                            ui.columns(2, |cols| {
                                for c_i in 0..2 {
                                    let idx = row_i * 2 + c_i;
                                    let (title, desc, val, theme_ic) = &cards[idx];
                                    let focused = this.modal_focus == idx;
                                    let w = cols[c_i].available_width();
                                    let (rect, resp) = cols[c_i]
                                        .allocate_exact_size(Vec2::new(w, 72.0), Sense::click());
                                    let p = cols[c_i].painter();

                                    p.rect_filled(
                                        rect,
                                        CornerRadius::same(14),
                                        if focused {
                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 52)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 12)
                                        },
                                    );
                                    p.rect_stroke(
                                        rect,
                                        CornerRadius::same(14),
                                        if focused {
                                            Stroke::new(2.0_f32, accent)
                                        } else {
                                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22))
                                        },
                                        egui::StrokeKind::Inside,
                                    );

                                    let ic_c = Pos2::new(rect.left() + 26.0, rect.center().y);
                                    p.circle_filled(
                                        ic_c,
                                        14.0,
                                        if focused {
                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 88)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 18)
                                        },
                                    );
                                    Self::draw_theme_icon(p, ic_c, *theme_ic, Color32::WHITE, accent);

                                    p.text(
                                        Pos2::new(rect.left() + 50.0, rect.top() + 24.0),
                                        Align2::LEFT_CENTER,
                                        *title,
                                        FontId::proportional(14.0),
                                        Color32::WHITE,
                                    );
                                    p.text(
                                        Pos2::new(rect.left() + 50.0, rect.bottom() - 22.0),
                                        Align2::LEFT_CENTER,
                                        *desc,
                                        FontId::proportional(11.0),
                                        Color32::from_rgb(185, 200, 224),
                                    );

                                    let pill_w = (val.len() as f32 * 6.8 + 20.0).clamp(64.0, 128.0);
                                    let pill_r = Rect::from_min_size(
                                        Pos2::new(rect.right() - pill_w - 12.0, rect.top() + 14.0),
                                        Vec2::new(pill_w, 24.0),
                                    );
                                    p.rect_filled(
                                        pill_r,
                                        CornerRadius::same(8),
                                        if focused {
                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 125)
                                        } else {
                                            Color32::from_rgba_unmultiplied(52, 211, 153, 42)
                                        },
                                    );
                                    p.text(
                                        pill_r.center(),
                                        Align2::CENTER_CENTER,
                                        val,
                                        FontId::proportional(11.5),
                                        Color32::WHITE,
                                    );

                                    if resp.clicked() {
                                        this.modal_focus = idx;
                                        clicked = Some(idx);
                                    }
                                }
                            });
                            ui.add_space(8.0);
                        }

                        // Live 60fps Focus Animation Preview Stage + Quick Remote Guide
                        ui.add_space(4.0);
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(10, 14, 24, 150))
                            .stroke(Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                            ))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::symmetric(14, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new("LIVE ANIMATION PREVIEW")
                                                .font(FontId::proportional(10.0))
                                                .strong()
                                                .color(accent),
                                        );
                                        ui.label(
                                            RichText::new(this.config.focus_anim.label())
                                                .font(FontId::proportional(14.5))
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new("OK Open · Hold OK Options · Down Clear RAM")
                                                .font(FontId::proportional(10.5))
                                                .color(Color32::from_rgb(175, 192, 218)),
                                        );
                                    });

                                    ui.add_space(24.0);

                                    // 3 live animated mini app orbs cycling focus every 1.1s at 60fps
                                    let (stage_rect, _) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width().max(220.0), 54.0),
                                        Sense::hover(),
                                    );
                                    let p = ui.painter();
                                    let t = this.start_time.elapsed().as_secs_f32();
                                    let cycle_dur = 1.15_f32;
                                    let active_orb = ((t / cycle_dur).floor() as usize) % 3;
                                    let phase = (t % cycle_dur) / cycle_dur; // 0..1 within current orb
                                    let orb_colors = [
                                        Color32::from_rgb(124, 58, 237),
                                        Color32::from_rgb(6, 182, 212),
                                        Color32::from_rgb(59, 130, 246),
                                    ];
                                    let orb_labels = ["S", "T", "N"];
                                    let spacing = 64.0_f32;
                                    let base_x = stage_rect.center().x - spacing;
                                    let base_y = stage_rect.center().y;

                                    // Sliding liquid-glass pill behind active orb
                                    let target_x = base_x + active_orb as f32 * spacing;
                                    let anim_x = ctx.animate_value_with_time(
                                        egui::Id::new("welcome_preview_x"),
                                        target_x,
                                        0.10,
                                    );
                                    p.rect_filled(
                                        Rect::from_center_size(
                                            Pos2::new(anim_x, base_y),
                                            Vec2::new(48.0, 46.0),
                                        ),
                                        CornerRadius::same(14),
                                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 38),
                                    );

                                    for k in 0..3 {
                                        let is_act = k == active_orb;
                                        let is_neigh = this.config.focus_anim == FocusAnimStyle::MagneticWave
                                            && active_orb.abs_diff(k) == 1;
                                        let lift = if is_act { -4.0 } else if is_neigh { -2.0 } else { 0.0 };
                                        let r = if is_act { 17.5 } else if is_neigh { 15.5 } else { 13.5 };
                                        let c = Pos2::new(base_x + k as f32 * spacing, base_y + lift);

                                        if is_act {
                                            match this.config.focus_anim {
                                                FocusAnimStyle::KineticRipple => {
                                                    if phase < 0.45 {
                                                        let f = phase / 0.45;
                                                        let ease = 1.0 - (1.0 - f).powi(3);
                                                        let rr = r + 2.0 + ease * 14.0;
                                                        let a = ((1.0 - f) * 220.0) as u8;
                                                        p.circle_stroke(
                                                            c,
                                                            rr,
                                                            Stroke::new(
                                                                2.2_f32 * (1.0 - f * 0.4),
                                                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a),
                                                            ),
                                                        );
                                                    }
                                                }
                                                FocusAnimStyle::AmbientGlow => {
                                                    for (m, al) in [(1.55, 26u8), (1.32, 46u8), (1.14, 68u8)] {
                                                        p.circle_filled(
                                                            c,
                                                            r * m,
                                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), al),
                                                        );
                                                    }
                                                }
                                                FocusAnimStyle::BreathingHalo => {
                                                    let w = (t * 4.2).sin() * 0.5 + 0.5;
                                                    p.circle_stroke(
                                                        c,
                                                        r + 3.0 + w * 4.5,
                                                        Stroke::new(
                                                            2.0_f32,
                                                            Color32::from_rgba_unmultiplied(
                                                                accent.r(),
                                                                accent.g(),
                                                                accent.b(),
                                                                (80.0 + w * 130.0) as u8,
                                                            ),
                                                        ),
                                                    );
                                                }
                                                FocusAnimStyle::MagneticWave | FocusAnimStyle::Minimal => {}
                                            }
                                        }

                                        p.circle_filled(c, r, orb_colors[k]);
                                        p.circle_stroke(
                                            c,
                                            r,
                                            if is_act {
                                                Stroke::new(2.2_f32, Color32::WHITE)
                                            } else {
                                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 65))
                                            },
                                        );
                                        p.text(
                                            c,
                                            Align2::CENTER_CENTER,
                                            orb_labels[k],
                                            FontId::proportional(if is_act { 13.0 } else { 11.0 }),
                                            Color32::WHITE,
                                        );
                                    }
                                    // Full native VSync (60/120Hz) while previewing animations on First Launch
                                    ctx.request_repaint();
                                });
                            });

                        ui.add_space(10.0);

                        // Primary Start CTA Button
                        let cta_focused = this.modal_focus == 4;
                        let full_w = ui.available_width();
                        let (cta_rect, cta_resp) =
                            ui.allocate_exact_size(Vec2::new(full_w, 44.0), Sense::click());
                        let p = ui.painter();
                        p.rect_filled(
                            cta_rect,
                            CornerRadius::same(14),
                            if cta_focused {
                                accent
                            } else {
                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 75)
                            },
                        );
                        if cta_focused {
                            p.rect_stroke(
                                cta_rect,
                                CornerRadius::same(14),
                                Stroke::new(2.2_f32, Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        }
                        p.text(
                            cta_rect.center(),
                            Align2::CENTER_CENTER,
                            "Start Manticore Launcher  ›",
                            FontId::proportional(15.5),
                            if cta_focused {
                                Color32::from_rgb(10, 14, 24)
                            } else {
                                Color32::WHITE
                            },
                        );
                        if cta_resp.clicked() {
                            clicked = Some(4);
                        }

                        if let Some(cidx) = clicked {
                            apply_welcome_card(this, cidx, ctx);
                        }
                    },
                );
            }
            ActiveModal::Weather => {
                // D-pad shortcuts inside Weather modal: Left/Right switch °C/°F or Refresh
                let mut toggle_unit = false;
                let mut do_refresh = false;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowLeft) {
                            self.modal_focus = 0;
                        } else if i.key_pressed(Key::ArrowRight) {
                            self.modal_focus = 1;
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            if self.modal_focus == 0 {
                                toggle_unit = true;
                            } else {
                                do_refresh = true;
                            }
                        }
                    });
                }
                if toggle_unit {
                    self.use_fahrenheit = !self.use_fahrenheit;
                }
                if do_refresh {
                    self.spawn_load_weather(ctx.clone());
                }

                self.draw_modal_shell(ctx, "London Weather Forecast", 780.0, 460.0, |this, ui, ctx| {
                    let accent = this.config.accent();
                    let t_fx = this.start_time.elapsed().as_secs_f32();
                    let motion_fx = this.config.live_sky_motion && !this.config.lightweight_mode;
                    if motion_fx {
                        ctx.request_repaint();
                    }
                    ui.horizontal(|ui| {
                        let unit_label = if this.use_fahrenheit {
                            "Switch to °C"
                        } else {
                            "Switch to °F"
                        };
                        if Self::modal_btn(ui, unit_label, false, this.modal_focus == 0, accent) {
                            this.use_fahrenheit = !this.use_fahrenheit;
                        }
                        if Self::modal_btn(ui, "↻ Refresh", false, this.modal_focus == 1, accent) {
                            this.spawn_load_weather(ctx.clone());
                        }
                    });
                    ui.add_space(10.0);

                    if let Some(w) = this.weather.clone() {
                        // Rounded Glass 3D Weather Stage Card with live weather_fx backdrop, 56x56 3D icon & wind compass
                        let (stage_rect, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 82.0),
                            Sense::hover(),
                        );
                        {
                            let sp = ui.painter().with_clip_rect(stage_rect);
                            sp.rect_filled(
                                stage_rect,
                                CornerRadius::same(14),
                                Color32::from_rgba_unmultiplied(12, 20, 38, 178),
                            );
                            let fx_params = WeatherFxParams {
                                scene: w.scene,
                                t: t_fx,
                                wind_kmh: w.wind_kmh as f32,
                                humidity: w.humidity as f32,
                                motion: motion_fx,
                                lightweight: true,
                                overlay_only: false,
                            };
                            weather_fx::draw_weather_effects(&sp, stage_rect, &fx_params);
                            sp.rect_stroke(
                                stage_rect,
                                CornerRadius::same(14),
                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 44)),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let inner_rect = stage_rect.shrink2(Vec2::new(14.0, 10.0));
                        ui.scope_builder(egui::UiBuilder::new().max_rect(inner_rect), |ui| {
                            ui.horizontal(|ui| {
                                let (wr, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                                Self::draw_weather_icon(ui.painter(), wr.center(), w.condition, 2.1, t_fx);
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(this.fmt_temp(w.temp_c))
                                        .font(FontId::proportional(38.0))
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.add_space(12.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(format!("{}  •  Feels like {}", w.condition, this.fmt_temp(w.feels_like_c)))
                                            .font(FontId::proportional(15.0))
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "Humidity {}%  •  Wind {} km/h  •  Rain {}%  •  Sunrise {}  •  Sunset {}",
                                            w.humidity, w.wind_kmh, w.precip_prob, w.sunrise, w.sunset
                                        ))
                                        .font(FontId::proportional(12.5))
                                        .color(Color32::from_rgb(200, 214, 236)),
                                    );
                                });
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    // Crisp vector wind-compass dial + speed badge
                                    let (cr, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
                                    let cp = ui.painter();
                                    let cc = cr.center();
                                    let rad = 18.0_f32;
                                    cp.circle_filled(cc, rad, Color32::from_rgba_unmultiplied(8, 14, 28, 125));
                                    cp.circle_stroke(cc, rad, Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(185, 215, 255, 85)));
                                    let ang = 0.65 + if motion_fx { (t_fx * 0.9).sin() * 0.14 } else { 0.0 };
                                    let tip = cc + Vec2::new(ang.cos() * 11.5, ang.sin() * 11.5);
                                    let tail = cc - Vec2::new(ang.cos() * 8.5, ang.sin() * 8.5);
                                    let perp = Vec2::new(-ang.sin(), ang.cos());
                                    cp.add(egui::Shape::convex_polygon(
                                        vec![
                                            tip,
                                            cc + perp * 3.2,
                                            tail,
                                            cc - perp * 3.2,
                                        ],
                                        accent,
                                        Stroke::NONE,
                                    ));
                                    cp.circle_filled(cc, 2.2, Color32::WHITE);
                                });
                            });
                        });

                        ui.add_space(14.0);
                        ui.label(
                            RichText::new("NEXT 8 HOURS")
                                .font(FontId::proportional(11.5))
                                .strong()
                                .color(accent),
                        );
                        ui.add_space(4.0);
                        ui.columns(w.hourly.len().clamp(1, 8), |cols| {
                            for (i, h) in w.hourly.iter().take(8).enumerate() {
                                cols[i].vertical_centered(|ui| {
                                    egui::Frame::NONE
                                        .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 14))
                                        .corner_radius(CornerRadius::same(10))
                                        .inner_margin(egui::Margin::symmetric(4, 8))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(&h.hour)
                                                    .font(FontId::proportional(11.5))
                                                    .color(Color32::from_rgb(200, 214, 235)),
                                            );
                                            ui.label(
                                                RichText::new(this.fmt_temp(h.temp_c))
                                                    .font(FontId::proportional(15.0))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.label(
                                                RichText::new(format!("{}%", h.precip_prob))
                                                    .font(FontId::proportional(11.0))
                                                    .color(accent),
                                            );
                                        });
                                });
                            }
                        });

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("5-DAY FORECAST")
                                .font(FontId::proportional(11.5))
                                .strong()
                                .color(accent),
                        );
                        ui.add_space(4.0);
                        ui.columns(w.daily.len().clamp(1, 5), |cols| {
                            for (i, d) in w.daily.iter().take(5).enumerate() {
                                cols[i].vertical_centered(|ui| {
                                    egui::Frame::NONE
                                        .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 16))
                                        .corner_radius(CornerRadius::same(12))
                                        .inner_margin(egui::Margin::symmetric(6, 10))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(&d.day)
                                                    .font(FontId::proportional(13.0))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            let (dr, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                                            Self::draw_weather_icon(ui.painter(), dr.center(), d.condition, 1.05, t_fx);
                                            ui.label(
                                                RichText::new(d.condition)
                                                    .font(FontId::proportional(11.0))
                                                    .color(Color32::from_rgb(195, 210, 232)),
                                            );
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} / {}",
                                                    this.fmt_temp(d.high_c),
                                                    this.fmt_temp(d.low_c)
                                                ))
                                                .font(FontId::proportional(14.0))
                                                .strong()
                                                .color(Color32::WHITE),
                                            );
                                            ui.label(
                                                RichText::new(format!("Rain {}%", d.precip_prob))
                                                    .font(FontId::proportional(11.0))
                                                    .color(accent),
                                            );
                                        });
                                });
                            }
                        });
                    } else {
                        ui.label("Fetching live London forecast from Open-Meteo...");
                    }
                });
            }

            ActiveModal::Theme => {
                // 9 options (perfect 3x3 Glass Card Grid in Grid mode, or grouped rows in List mode!)
                const THEME_COUNT: usize = 9;
                const THEME_COLS: usize = 3;
                let is_grid = self.config.settings_view == SettingsViewMode::Grid;
                let mut step_dir: i8 = 0;

                if allow_keys {
                    ctx.input(|i| {
                        let up = i.key_pressed(Key::ArrowUp);
                        let down = i.key_pressed(Key::ArrowDown);
                        let left = i.key_pressed(Key::ArrowLeft);
                        let right = i.key_pressed(Key::ArrowRight);
                        let ok = i.key_pressed(Key::Enter) || i.key_pressed(Key::Space);

                        if is_grid {
                            let col = self.modal_focus % THEME_COLS;
                            if left && col > 0 {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            } else if right && col + 1 < THEME_COLS && self.modal_focus + 1 < THEME_COUNT {
                                self.modal_focus += 1;
                                self.modal_focus_changed = true;
                            } else if up {
                                if self.modal_focus >= THEME_COLS {
                                    self.modal_focus -= THEME_COLS;
                                    self.modal_focus_changed = true;
                                } else {
                                    self.modal_close_focused = true;
                                }
                            } else if down && self.modal_focus + THEME_COLS < THEME_COUNT {
                                self.modal_focus += THEME_COLS;
                                self.modal_focus_changed = true;
                            } else if ok {
                                step_dir = 1;
                            }
                        } else {
                            if down {
                                self.modal_focus = (self.modal_focus + 1).min(THEME_COUNT - 1);
                                self.modal_focus_changed = true;
                            } else if up {
                                if self.modal_focus == 0 {
                                    self.modal_close_focused = true;
                                } else {
                                    self.modal_focus -= 1;
                                    self.modal_focus_changed = true;
                                }
                            } else if ok || right {
                                step_dir = 1;
                            } else if left {
                                step_dir = -1;
                            }
                        }
                    });
                }

                let apply_theme_step = |this: &mut Self, row: usize, dir: i8, ctx: &egui::Context| {
                    match row {
                        0 => {
                            let len = AstryxThemeId::ALL.len();
                            let idx = AstryxThemeId::ALL
                                .iter()
                                .position(|t| *t == this.config.astryx_theme)
                                .unwrap_or(0);
                            let next = if dir >= 0 { (idx + 1) % len } else { (idx + len - 1) % len };
                            this.config.astryx_theme = AstryxThemeId::ALL[next];
                            this.save_config();
                        }
                        1 => {
                            let len = WeatherScene::ALL.len();
                            let idx = WeatherScene::ALL
                                .iter()
                                .position(|s| *s == this.config.weather_scene)
                                .unwrap_or(0);
                            let next = if dir >= 0 { (idx + 1) % len } else { (idx + len - 1) % len };
                            this.config.weather_scene = WeatherScene::ALL[next];
                            this.save_config();
                            this.ensure_wallpaper(ctx.clone());
                        }
                        2 => {
                            let len = ACCENT_PRESETS.len();
                            this.config.accent_idx = if dir >= 0 {
                                (this.config.accent_idx + 1) % len
                            } else {
                                (this.config.accent_idx + len - 1) % len
                            };
                            this.save_config();
                        }
                        3 => {
                            let len = FocusAnimStyle::ALL.len();
                            let idx = FocusAnimStyle::ALL
                                .iter()
                                .position(|a| *a == this.config.focus_anim)
                                .unwrap_or(0);
                            let next = if dir >= 0 { (idx + 1) % len } else { (idx + len - 1) % len };
                            this.config.focus_anim = FocusAnimStyle::ALL[next];
                            this.save_config();
                        }
                        4 => {
                            this.config.modal_pop_in = !this.config.modal_pop_in;
                            this.save_config();
                        }
                        5 => {
                            this.config.menu_transparency = !this.config.menu_transparency;
                            this.save_config();
                        }
                        6 => {
                            if dir >= 0 {
                                // OK / Right cycles cleanly through opacity presets (wraps back to 45%)
                                let cur = (this.config.menu_opacity * 100.0).round() as i32;
                                this.config.menu_opacity = if cur < 55 {
                                    0.60
                                } else if cur < 70 {
                                    0.72
                                } else if cur < 82 {
                                    0.85
                                } else if cur < 92 {
                                    0.95
                                } else {
                                    0.45
                                };
                            } else {
                                this.config.menu_opacity =
                                    (this.config.menu_opacity - 0.08).clamp(0.35, 0.96);
                            }
                            this.save_config();
                        }
                        7 => {
                            this.config.bg_blur = if dir >= 0 {
                                (this.config.bg_blur + 1) % 6
                            } else {
                                (this.config.bg_blur + 5) % 6
                            };
                            this.save_config();
                            this.ensure_wallpaper(ctx.clone());
                        }
                        8 => {
                            this.config.live_sky_motion = !this.config.live_sky_motion;
                            this.save_config();
                        }
                        _ => {}
                    }
                };

                if step_dir != 0 {
                    apply_theme_step(self, self.modal_focus, step_dir, ctx);
                }

                let theme_title = if is_grid {
                    "Theme & Glass Customiser  ·  D-Pad navigate · OK change"
                } else {
                    "Theme & Glass Customiser  ·  Up/Down move · OK change"
                };

                self.draw_modal_shell(
                    ctx,
                    theme_title,
                    820.0,
                    440.0,
                    |this, ui, ctx| {
                        let accent = this.config.accent();
                        let accent_name =
                            ACCENT_PRESETS[this.config.accent_idx % ACCENT_PRESETS.len()].0;

                        let rows: [(&str, String, bool); 9] = [
                            ("Manticore Theme", this.config.astryx_theme.label().to_string(), true),
                            ("Live Wallpaper", this.config.weather_scene.label().to_string(), true),
                            ("Accent Color", accent_name.to_string(), true),
                            ("60fps Focus Anim", this.config.focus_anim.label().to_string(), true),
                            (
                                "Modal Pop-In",
                                if this.config.modal_pop_in { "ON (85ms)" } else { "OFF" }.to_string(),
                                this.config.modal_pop_in,
                            ),
                            (
                                "Menu Transparency",
                                if this.config.menu_transparency { "ON" } else { "OFF" }.to_string(),
                                this.config.menu_transparency,
                            ),
                            (
                                "Menu Opacity",
                                format!("{}%", (this.config.menu_opacity * 100.0).round() as i32),
                                true,
                            ),
                            (
                                "Background Blur",
                                if this.config.bg_blur == 0 {
                                    "OFF (HD)".to_string()
                                } else {
                                    format!("Level {}/5", this.config.bg_blur)
                                },
                                this.config.bg_blur > 0,
                            ),
                            (
                                "Real-Time Sky",
                                if this.config.live_sky_motion { "ON" } else { "OFF" }.to_string(),
                                this.config.live_sky_motion,
                            ),
                        ];

                        let mut clicked_row: Option<usize> = None;

                        if this.config.settings_view == SettingsViewMode::Grid {
                            // Perfect 3x3 Glass Card Grid — all 9 options fit on 1 screen with zero scrolling!
                            for (row_i, chunk) in rows.chunks(THEME_COLS).enumerate() {
                                ui.columns(THEME_COLS, |cols| {
                                    for (c_i, (label, val, is_on)) in chunk.iter().enumerate() {
                                        let idx = row_i * THEME_COLS + c_i;
                                        let focused = this.modal_focus == idx;
                                        let w = cols[c_i].available_width();
                                        let (rect, resp) = cols[c_i]
                                            .allocate_exact_size(Vec2::new(w, 86.0), Sense::click());
                                        let p = cols[c_i].painter();

                                        p.rect_filled(
                                            rect,
                                            CornerRadius::same(14),
                                            if focused {
                                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 50)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                                            },
                                        );
                                        p.rect_stroke(
                                            rect,
                                            CornerRadius::same(14),
                                            if focused {
                                                Stroke::new(2.0_f32, accent)
                                            } else {
                                                Stroke::new(
                                                    1.0_f32,
                                                    Color32::from_rgba_unmultiplied(255, 255, 255, 22),
                                                )
                                            },
                                            egui::StrokeKind::Inside,
                                        );

                                        // Top-left frosted circle with color-coded vector icon inside
                                        let ic_c = Pos2::new(rect.left() + 26.0, rect.top() + 26.0);
                                        let tc = Self::theme_icon_color(idx, accent);
                                        p.circle_filled(
                                            ic_c,
                                            13.5,
                                            if focused {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 34)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 18)
                                            },
                                        );
                                        Self::draw_theme_icon(p, ic_c, idx, tc, accent);

                                        // Top-right color-coded value pill
                                        let pill_w = (val.len() as f32 * 6.8 + 20.0).clamp(52.0, 128.0);
                                        let pill_rect = Rect::from_min_size(
                                            Pos2::new(rect.right() - pill_w - 12.0, rect.top() + 14.0),
                                            Vec2::new(pill_w, 24.0),
                                        );
                                        p.rect_filled(
                                            pill_rect,
                                            CornerRadius::same(8),
                                            if focused {
                                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 120)
                                            } else if *is_on {
                                                Color32::from_rgba_unmultiplied(52, 211, 153, 42)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                                            },
                                        );
                                        p.text(
                                            pill_rect.center(),
                                            Align2::CENTER_CENTER,
                                            val,
                                            FontId::proportional(11.5),
                                            Color32::WHITE,
                                        );

                                        // Bottom-left bold title
                                        p.text(
                                            Pos2::new(rect.left() + 14.0, rect.bottom() - 18.0),
                                            Align2::LEFT_CENTER,
                                            *label,
                                            FontId::proportional(13.5),
                                            if focused { Color32::WHITE } else { Color32::from_rgb(225, 233, 246) },
                                        );

                                        if resp.clicked() {
                                            this.modal_focus = idx;
                                            clicked_row = Some(idx);
                                        }
                                    }
                                });
                                ui.add_space(10.0);
                            }
                        } else {
                        for (idx, (label, val, is_on)) in rows.iter().enumerate() {
                            let section = match idx {
                                0 => Some("THEME & LIVE WALLPAPER"),
                                3 => Some("60FPS ANIMATIONS"),
                                5 => Some("GLASS, BLUR & MOTION"),
                                _ => None,
                            };
                            if let Some(sec) = section {
                                if idx > 0 {
                                    ui.add_space(6.0);
                                }
                                ui.label(
                                    RichText::new(sec)
                                        .font(FontId::proportional(10.5))
                                        .strong()
                                        .color(accent),
                                );
                                ui.add_space(3.0);
                            }

                            let focused = this.modal_focus == idx;
                            let row_resp = egui::Frame::NONE
                                .fill(if focused {
                                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 38)
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 9)
                                })
                                .stroke(if focused {
                                    Stroke::new(1.5_f32, accent)
                                } else {
                                    Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 16),
                                    )
                                })
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(egui::Margin::symmetric(12, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let (dot_r, _) =
                                            ui.allocate_exact_size(Vec2::new(5.0, 22.0), Sense::hover());
                                        if focused {
                                            ui.painter().rect_filled(
                                                Rect::from_center_size(dot_r.center(), Vec2::new(3.5, 18.0)),
                                                CornerRadius::same(2),
                                                accent,
                                            );
                                        }
                                        let (ic_r, _) =
                                            ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                                        let tc = Self::theme_icon_color(idx, accent);
                                        ui.painter().circle_filled(
                                            ic_r.center(),
                                            11.5,
                                            if focused {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 32)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                                            },
                                        );
                                        Self::draw_theme_icon(ui.painter(), ic_r.center(), idx, tc, accent);
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(*label)
                                                .font(FontId::proportional(13.5))
                                                .strong()
                                                .color(if focused {
                                                    Color32::WHITE
                                                } else {
                                                    Color32::from_rgb(225, 233, 246)
                                                }),
                                        );
                                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                            let pill_fill = if focused {
                                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 95)
                                            } else if *is_on {
                                                Color32::from_rgba_unmultiplied(52, 211, 153, 38)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 14)
                                            };
                                            let pill_stroke = if focused {
                                                Stroke::new(1.6_f32, Color32::WHITE)
                                            } else if *is_on {
                                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(52, 211, 153, 120))
                                            } else {
                                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24))
                                            };
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new(val)
                                                            .font(FontId::proportional(12.0))
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    )
                                                    .fill(pill_fill)
                                                    .stroke(pill_stroke)
                                                    .corner_radius(CornerRadius::same(8))
                                                    .min_size(Vec2::new(136.0, 26.0)),
                                                )
                                                .clicked()
                                            {
                                                this.modal_focus = idx;
                                                clicked_row = Some(idx);
                                            }
                                        });
                                    });
                                })
                                .response;
                            if focused && this.modal_focus_changed {
                                row_resp.scroll_to_me(Some(Align::Center));
                                this.modal_focus_changed = false;
                            }
                            ui.add_space(3.0);
                        }
                        }
                        if let Some(r) = clicked_row {
                            apply_theme_step(this, r, 1, ctx);
                        }
                    },
                );
            }

            ActiveModal::Settings => {
                // =====================================================================
                // Option 04: Cinema Ribbon & Live Preview Settings Studio
                //   Top floating 5-tab Cinema Ribbon + 60/40 Split Glass Stage
                // =====================================================================
                let jni_back = bridge::take_back_pressed();
                let key_back =
                    ctx.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Backspace));
                if (jni_back || key_back)
                    && self.last_back_handled.elapsed() > Duration::from_millis(260)
                {
                    self.last_back_handled = Instant::now();
                    self.close_modal_step();
                    return;
                }

                // 4 Ribbon Categories: (label, icon_id)
                const TABS: [(&str, usize); 4] = [
                    ("Appearance", 201),
                    ("Weather & HUD", 4),
                    ("Apps", 2),
                    ("System", 204),
                ];

                // Kind: 0 = bool toggle pill, 1 = cycle value badge, 2 = submenu / action chevron
                struct SettingRow {
                    label: &'static str,
                    desc: &'static str,
                    val: String,
                    is_on: bool,
                    icon_id: usize,
                    kind: u8,
                }

                self.settings_tab = self.settings_tab.min(TABS.len() - 1);
                let tab = self.settings_tab;

                let rows: Vec<SettingRow> = match tab {
                    // Tab 0: Appearance (11 items)
                    0 => vec![
                        SettingRow {
                            label: "Theme & Glass",
                            desc: "Customize surface tint, 4K live weather or shader wallpaper, accent hue, and frosted glass blur.",
                            val: self.config.astryx_theme.label().replace("Manticore ", ""),
                            is_on: true,
                            icon_id: 201,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Home Layout",
                            desc: "Switch between Zenith Horizon floating bottom dock and Classic full-screen App Grid.",
                            val: self.config.layout_style.label().to_string(),
                            is_on: true,
                            icon_id: 0,
                            kind: 1,
                        },
                        SettingRow {
                            label: "Screensaver Style",
                            desc: "Pick the centered ambient clock aesthetic shown when your TV sits idle.",
                            val: self.config.screensaver_style.label().to_string(),
                            is_on: self.config.ambient_timeout_secs > 0,
                            icon_id: 8,
                            kind: 1,
                        },
                        SettingRow {
                            label: "Ambient Clock Timer",
                            desc: "Idle timeout before Manticore dims the home grid into the static centered screensaver.",
                            val: match self.config.ambient_timeout_secs {
                                0 => "OFF".to_string(),
                                60 => "1 min".to_string(),
                                180 => "3 min".to_string(),
                                _ => "5 min".to_string(),
                            },
                            is_on: self.config.ambient_timeout_secs > 0,
                            icon_id: 3,
                            kind: 1,
                        },
                        SettingRow {
                            label: "App Icon Size",
                            desc: "Scale home screen app tiles for comfortable 10-foot living-room readability.",
                            val: self.config.icon_size.label().to_string(),
                            is_on: true,
                            icon_id: 1,
                            kind: 1,
                        },
                        SettingRow {
                            label: "Clock & Weather Header",
                            desc: "Display live time, date, and weather headline in the top-left of the home screen.",
                            val: if self.config.show_header { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_header,
                            icon_id: 3,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Show App Labels",
                            desc: "Display app names underneath each icon tile on the home screen.",
                            val: if self.config.show_labels { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_labels,
                            icon_id: 5,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Auto Night Dimming",
                            desc: "Gently dim background wallpaper luminance during late evening viewing hours.",
                            val: if self.config.auto_night_dim { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.auto_night_dim,
                            icon_id: 8,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Lightweight Mode",
                            desc: "Reduce tessellation detail and shader glow for lowest CPU/VRAM usage on older TVs.",
                            val: if self.config.lightweight_mode { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.lightweight_mode,
                            icon_id: 14,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Allow VRR (Adaptive Refresh)",
                            desc: if self.vrr_supported {
                                "Seamless variable refresh rate supported: steps display Hz cleanly between idle, scenes, and 120Hz motion."
                            } else {
                                "Allow seamless Android adaptive refresh voting when supported by TV panel & HDMI input."
                            },
                            val: if !self.config.allow_vrr {
                                "OFF".to_string()
                            } else if self.vrr_supported {
                                format!("ON · {:.0}Hz", self.display_hz)
                            } else {
                                "ON".to_string()
                            },
                            is_on: self.config.allow_vrr,
                            icon_id: 14,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Auto Background Frame Rate",
                            desc: "Automatically tune backdrop & weather FX FPS to the optimal cadence for scene motion and GPU headroom.",
                            val: if self.config.auto_bg_fps {
                                format!("AUTO · {:.0} FPS", self.adaptive_bg_fps)
                            } else {
                                format!("MAX {:.0}Hz", self.max_display_hz)
                            },
                            is_on: self.config.auto_bg_fps,
                            icon_id: 202,
                            kind: 0,
                        },
                    ],
                    // Tab 1: Weather & HUD (6 items)
                    1 => vec![
                        SettingRow {
                            label: "Live Weather Forecast",
                            desc: "Fetch and show real-time temperature and sky conditions in the header and ambient clock.",
                            val: if self.config.show_weather { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_weather,
                            icon_id: 4,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Weather City",
                            desc: "Choose the city coordinates used for local forecast and temperature readouts.",
                            val: self
                                .config
                                .weather_city
                                .split('·')
                                .next()
                                .unwrap_or("London")
                                .trim()
                                .to_string(),
                            is_on: true,
                            icon_id: 4,
                            kind: 2,
                        },
                        SettingRow {
                            label: "24-Hour UK Clock",
                            desc: "Display 24-hour time (21:42) instead of 12-hour AM/PM formatting.",
                            val: if self.config.clock_24h { "24h" } else { "12h" }.to_string(),
                            is_on: self.config.clock_24h,
                            icon_id: 6,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Live Status Pill",
                            desc: "Show compact Wi-Fi, VPN shield, and free memory indicator on the home screen.",
                            val: if self.config.show_status_pill { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_status_pill,
                            icon_id: 7,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Now Playing Pill",
                            desc: "Surface active music or media playback status directly on the home screen.",
                            val: if self.config.show_now_playing { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_now_playing,
                            icon_id: 7,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Performance HUD Overlay",
                            desc: "Configure the floating FPS, refresh rate, network, RAM, CPU, and GPU telemetry bar.",
                            val: if self.config.show_fps_meter { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_fps_meter,
                            icon_id: 14,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Realistic Weather FX Overlay",
                            desc: "Layer live city rain, storm lightning, snow, or mist over satellite & custom wallpapers.",
                            val: if self.config.weather_fx_overlay { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.weather_fx_overlay,
                            icon_id: 4,
                            kind: 0,
                        },
                    ],
                    // Tab 2: Apps & Library (6 items)
                    2 => vec![
                        SettingRow {
                            label: "App Sort Order",
                            desc: "Order your app library alphabetically (A–Z) or by most recently launched apps first.",
                            val: match self.config.sort_order {
                                SortOrder::Alpha => "A–Z".to_string(),
                                SortOrder::Recent => "Recent".to_string(),
                            },
                            is_on: true,
                            icon_id: 2,
                            kind: 1,
                        },
                        SettingRow {
                            label: "App Folders",
                            desc: "Organize streaming, gaming, and utility apps into clean custom home folders.",
                            val: format!("{} folders", self.config.app_folders.len()),
                            is_on: !self.config.app_folders.is_empty(),
                            icon_id: 201,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Mobile / Sideloaded Apps",
                            desc: "Include sideloaded phone APKs without Android TV Leanback banners in your library.",
                            val: if self.config.show_mobile_apps { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_mobile_apps,
                            icon_id: 9,
                            kind: 0,
                        },
                        SettingRow {
                            label: "System Apps",
                            desc: "Reveal built-in Android TV system packages alongside your installed apps.",
                            val: if self.config.show_system_apps { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.show_system_apps,
                            icon_id: 10,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Auto-Clear RAM on Home",
                            desc: "Automatically trim idle background processes whenever you return to Manticore Home.",
                            val: if self.config.auto_clear_ram_on_home { "ON" } else { "OFF" }.to_string(),
                            is_on: self.config.auto_clear_ram_on_home,
                            icon_id: 101,
                            kind: 0,
                        },
                        SettingRow {
                            label: "Restore Hidden Apps",
                            desc: "Unhide any apps you previously concealed from the home screen grid.",
                            val: format!("Unhide ({})", self.config.hidden_apps.len()),
                            is_on: !self.config.hidden_apps.is_empty(),
                            icon_id: 12,
                            kind: 2,
                        },
                    ],
                    // Tab 4: System & Power (7 items)
                    _ => vec![
                        SettingRow {
                            label: "Startup Options",
                            desc: "Choose whether booting stays on Manticore Home, launches an app, or switches HDMI input.",
                            val: self.config.startup_mode.label().to_string(),
                            is_on: self.config.startup_mode != StartupMode::Home,
                            icon_id: 100,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Default Home Launcher",
                            desc: "Open Android TV Home App picker to verify or set Manticore as your default launcher.",
                            val: if self.is_default_home {
                                "Active".to_string()
                            } else {
                                "Set Default".to_string()
                            },
                            is_on: self.is_default_home,
                            icon_id: 11,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Power & Devices",
                            desc: "Access TV sleep, reboot, Bluetooth remotes, and connected display device controls.",
                            val: "BT · Sleep".to_string(),
                            is_on: false,
                            icon_id: 100,
                            kind: 2,
                        },
                        SettingRow {
                            label: "AirPlay & Google Cast",
                            desc: "Manage built-in AirPlay Audio/Video/Photo receiver, Google Cast status, and Web Cast.",
                            val: {
                                let ap = self.airplay.snapshot();
                                if self.cast_playback.active
                                    || ap.audio_active
                                    || ap.video_active
                                    || ap.photo_active
                                {
                                    "Casting".to_string()
                                } else if self.config.airplay_enabled
                                    && self.cast_env.google_cast_installed
                                {
                                    "AirPlay + Cast".to_string()
                                } else if self.cast_env.google_cast_installed {
                                    "Cast Ready".to_string()
                                } else if self.config.airplay_enabled {
                                    "AirPlay ON".to_string()
                                } else {
                                    "OFF".to_string()
                                }
                            },
                            is_on: self.config.airplay_enabled
                                || self.cast_env.google_cast_installed,
                            icon_id: 16,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Phone Companion",
                            desc: "Control settings, upload 4K wallpapers, cast media, or manage backups from your phone.",
                            val: format!(":{}", WEB_COMPANION_PORT),
                            is_on: self.config.web_companion_enabled,
                            icon_id: 200,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Backup & Restore",
                            desc: "Export or import your full Manticore launcher configuration as a portable JSON snapshot.",
                            val: "JSON".to_string(),
                            is_on: false,
                            icon_id: 102,
                            kind: 2,
                        },
                        SettingRow {
                            label: "App Updates",
                            desc: "Check GitHub Releases for newer Manticore Rust Launcher builds and install OTA.",
                            val: match &self.updater_state {
                                UpdaterState::Available(r) => format!("v{} NEW", r.version),
                                UpdaterState::Downloading { .. } => "Downloading".to_string(),
                                UpdaterState::ReadyToInstall { .. }
                                | UpdaterState::NeedPermission { .. } => "Install".to_string(),
                                UpdaterState::Checking => "Checking...".to_string(),
                                _ => format!("v{}", self.app_version),
                            },
                            is_on: self.has_update_available(),
                            icon_id: 13,
                            kind: 2,
                        },
                        SettingRow {
                            label: "Buy Me a Coffee",
                            desc: "Support independent pure-Rust Android TV development via QR code.",
                            val: "Support".to_string(),
                            is_on: false,
                            icon_id: 15,
                            kind: 2,
                        },
                    ],
                };

                let row_count = rows.len();
                if self.modal_focus >= row_count {
                    self.modal_focus = row_count.saturating_sub(1);
                }

                // D-Pad Input Handling across Ribbon / List / QuickBar
                let mut activate_list: Option<(usize, usize)> = None;
                let mut activate_quick: Option<usize> = None;
                let mut close_now = false;

                if allow_keys {
                    ctx.input(|i| {
                        let up = i.key_pressed(Key::ArrowUp);
                        let down = i.key_pressed(Key::ArrowDown);
                        let left = i.key_pressed(Key::ArrowLeft);
                        let right = i.key_pressed(Key::ArrowRight);
                        let ok = i.key_pressed(Key::Enter) || i.key_pressed(Key::Space);

                        match self.settings_zone {
                            SettingsZone::Ribbon => {
                                if left {
                                    self.settings_ribbon_focus =
                                        self.settings_ribbon_focus.saturating_sub(1);
                                    if self.settings_ribbon_focus < TABS.len() {
                                        self.settings_tab = self.settings_ribbon_focus;
                                        self.modal_focus = 0;
                                        self.modal_focus_changed = true;
                                    }
                                } else if right {
                                    self.settings_ribbon_focus =
                                        (self.settings_ribbon_focus + 1).min(TABS.len());
                                    if self.settings_ribbon_focus < TABS.len() {
                                        self.settings_tab = self.settings_ribbon_focus;
                                        self.modal_focus = 0;
                                        self.modal_focus_changed = true;
                                    }
                                } else if down {
                                    self.settings_zone = SettingsZone::List;
                                    self.modal_focus_changed = true;
                                } else if ok {
                                    if self.settings_ribbon_focus == TABS.len() {
                                        close_now = true;
                                    } else {
                                        self.settings_tab = self.settings_ribbon_focus;
                                        self.settings_zone = SettingsZone::List;
                                        self.modal_focus_changed = true;
                                    }
                                }
                            }
                            SettingsZone::List => {
                                if up {
                                    if self.modal_focus == 0 {
                                        self.settings_zone = SettingsZone::Ribbon;
                                        self.settings_ribbon_focus = self.settings_tab;
                                    } else {
                                        self.modal_focus -= 1;
                                        self.modal_focus_changed = true;
                                    }
                                } else if down {
                                    if self.modal_focus + 1 < row_count {
                                        self.modal_focus += 1;
                                        self.modal_focus_changed = true;
                                    }
                                } else if left {
                                    self.settings_zone = SettingsZone::Ribbon;
                                    self.settings_ribbon_focus = self.settings_tab;
                                } else if right {
                                    self.settings_zone = SettingsZone::QuickBar;
                                    self.settings_sys_col = 0;
                                } else if ok {
                                    activate_list = Some((self.settings_tab, self.modal_focus));
                                }
                            }
                            SettingsZone::QuickBar => {
                                if self.settings_sys_col < 4 {
                                    if left {
                                        if self.settings_sys_col == 0 {
                                            self.settings_zone = SettingsZone::List;
                                        } else {
                                            self.settings_sys_col -= 1;
                                        }
                                    } else if right {
                                        self.settings_sys_col = (self.settings_sys_col + 1).min(3);
                                    } else if down {
                                        self.settings_sys_col = 4;
                                    } else if up {
                                        self.settings_zone = SettingsZone::Ribbon;
                                        self.settings_ribbon_focus = self.settings_tab;
                                    } else if ok {
                                        activate_quick = Some(self.settings_sys_col);
                                    }
                                } else {
                                    // settings_sys_col == 4 (Boost RAM full-width button)
                                    if up {
                                        self.settings_sys_col = 0;
                                    } else if left {
                                        self.settings_zone = SettingsZone::List;
                                    } else if ok {
                                        activate_quick = Some(4);
                                    }
                                }
                            }
                        }
                    });
                }

                if close_now {
                    self.close_modal_step();
                    return;
                }

                // Scrim & smooth modal pop-in scaling
                let screen = ctx.screen_rect();
                let dim = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Middle,
                    egui::Id::new("settings_ribbon_scrim"),
                ));
                dim.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(4, 6, 14, 182));

                let fill = self.config.modal_fill();
                let accent = self.config.accent();
                let pop_scale = if self.config.modal_pop_in && !self.config.lightweight_mode {
                    let el = self.modal_opened_at.elapsed().as_secs_f32();
                    if el < 0.085 {
                        ctx.request_repaint();
                        let frac = (el / 0.085).clamp(0.0, 1.0);
                        let ease = 1.0 - (1.0 - frac).powi(3);
                        0.94 + 0.06 * ease
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };

                let stage_w = ((screen.width() - 44.0).min(912.0)) * pop_scale;
                let stage_h = ((screen.height() - 62.0).min(472.0)) * pop_scale;
                let ribbon_h = 48.0_f32;
                let gap_v = 12.0_f32;
                let gap_h = 12.0_f32;
                let body_h = (stage_h - ribbon_h - gap_v).max(320.0);
                let left_w = ((stage_w - gap_h) * 0.575).floor();
                let right_w = (stage_w - gap_h - left_w).floor();
                let stage_origin = Pos2::new(
                    (screen.center().x - stage_w * 0.5).round(),
                    (screen.center().y - stage_h * 0.5 - 6.0).round().max(14.0),
                );

                let mut clicked_tab: Option<usize> = None;
                let mut clicked_close = false;

                egui::Area::new(egui::Id::new("settings_cinema_stage"))
                    .fixed_pos(stage_origin)
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(stage_w, stage_h),
                            egui::Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;

                                // -------------------------------------------------------------
                                // 1. TOP FLOATING CINEMA RIBBON
                                // -------------------------------------------------------------
                                egui::Frame::NONE
                                    .fill(fill)
                                    .stroke(Stroke::new(
                                        1.3_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 48),
                                    ))
                                    .corner_radius(CornerRadius::same(16))
                                    .inner_margin(egui::Margin::symmetric(14, 7))
                                    .show(ui, |ui| {
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(stage_w - 28.0, ribbon_h - 14.0),
                                            egui::Layout::left_to_right(Align::Center),
                                            |ui| {
                                                // Brand mark
                                                ui.label(
                                                    RichText::new("MANTICORE")
                                                        .font(FontId::proportional(13.5))
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                );
                                                ui.add_space(5.0);
                                                ui.label(
                                                    RichText::new("/ Settings")
                                                        .font(FontId::proportional(12.0))
                                                        .color(Color32::from_rgb(154, 172, 200)),
                                                );
                                                ui.add_space(16.0);

                                                // 5 Category Pill Tabs
                                                let tab_widths = [108.0_f32, 126.0, 100.0, 74.0, 86.0];
                                                for (t_idx, (t_lbl, t_icon)) in TABS.iter().enumerate() {
                                                    let is_active = tab == t_idx;
                                                    let is_focused =
                                                        self.settings_zone == SettingsZone::Ribbon
                                                            && self.settings_ribbon_focus == t_idx;
                                                    let pill_w = tab_widths[t_idx];
                                                    let (r, resp) = ui.allocate_exact_size(
                                                        Vec2::new(pill_w, 31.0),
                                                        Sense::click(),
                                                    );
                                                    let p = ui.painter();
                                                    let bg = if is_focused {
                                                        Color32::from_rgba_unmultiplied(
                                                            accent.r(),
                                                            accent.g(),
                                                            accent.b(),
                                                            96,
                                                        )
                                                    } else if is_active {
                                                        Color32::from_rgba_unmultiplied(
                                                            accent.r(),
                                                            accent.g(),
                                                            accent.b(),
                                                            46,
                                                        )
                                                    } else {
                                                        Color32::from_rgba_unmultiplied(
                                                            255, 255, 255, 8,
                                                        )
                                                    };
                                                    let stroke = if is_focused {
                                                        Stroke::new(2.0_f32, Color32::WHITE)
                                                    } else if is_active {
                                                        Stroke::new(1.3_f32, accent)
                                                    } else {
                                                        Stroke::new(
                                                            1.0_f32,
                                                            Color32::from_rgba_unmultiplied(
                                                                255, 255, 255, 18,
                                                            ),
                                                        )
                                                    };
                                                    p.rect_filled(r, CornerRadius::same(10), bg);
                                                    p.rect_stroke(
                                                        r,
                                                        CornerRadius::same(10),
                                                        stroke,
                                                        egui::StrokeKind::Inside,
                                                    );
                                                    let ic_c =
                                                        Pos2::new(r.left() + 16.0, r.center().y);
                                                    let ic_col = if is_active || is_focused {
                                                        Color32::WHITE
                                                    } else {
                                                        Self::setting_icon_color(*t_icon)
                                                    };
                                                    Self::draw_setting_icon(
                                                        p, ic_c, *t_icon, ic_col,
                                                    );
                                                    p.text(
                                                        Pos2::new(r.left() + 30.0, r.center().y),
                                                        Align2::LEFT_CENTER,
                                                        *t_lbl,
                                                        FontId::proportional(11.8),
                                                        if is_active || is_focused {
                                                            Color32::WHITE
                                                        } else {
                                                            Color32::from_rgb(198, 212, 232)
                                                        },
                                                    );
                                                    if resp.clicked() {
                                                        clicked_tab = Some(t_idx);
                                                    }
                                                    ui.add_space(6.0);
                                                }

                                                // Right side: Live clock + Close (×) button
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        let close_focused =
                                                            self.settings_zone == SettingsZone::Ribbon
                                                                && self.settings_ribbon_focus
                                                                    == TABS.len();
                                                        let (cr, cresp) = ui.allocate_exact_size(
                                                            Vec2::splat(28.0),
                                                            Sense::click(),
                                                        );
                                                        let cp = ui.painter();
                                                        let cc = cr.center();
                                                        cp.circle_filled(
                                                            cc,
                                                            13.0,
                                                            if close_focused {
                                                                accent
                                                            } else {
                                                                Color32::from_rgba_unmultiplied(
                                                                    255, 255, 255, 22,
                                                                )
                                                            },
                                                        );
                                                        cp.circle_stroke(
                                                            cc,
                                                            13.0,
                                                            if close_focused {
                                                                Stroke::new(2.0_f32, Color32::WHITE)
                                                            } else {
                                                                Stroke::new(
                                                                    1.0_f32,
                                                                    Color32::from_rgba_unmultiplied(
                                                                        accent.r(),
                                                                        accent.g(),
                                                                        accent.b(),
                                                                        155,
                                                                    ),
                                                                )
                                                            },
                                                        );
                                                        let xs = Stroke::new(1.9_f32, Color32::WHITE);
                                                        cp.line_segment(
                                                            [
                                                                cc + Vec2::new(-4.2, -4.2),
                                                                cc + Vec2::new(4.2, 4.2),
                                                            ],
                                                            xs,
                                                        );
                                                        cp.line_segment(
                                                            [
                                                                cc + Vec2::new(4.2, -4.2),
                                                                cc + Vec2::new(-4.2, 4.2),
                                                            ],
                                                            xs,
                                                        );
                                                        if cresp.clicked() {
                                                            clicked_close = true;
                                                        }

                                                        ui.add_space(10.0);
                                                        ui.label(
                                                            RichText::new(&self.cached_time_str)
                                                                .font(FontId::proportional(12.0))
                                                                .strong()
                                                                .color(Color32::from_rgb(
                                                                    220, 232, 248,
                                                                )),
                                                        );
                                                        ui.add_space(5.0);
                                                        let (dr, _) = ui.allocate_exact_size(
                                                            Vec2::splat(8.0),
                                                            Sense::hover(),
                                                        );
                                                        ui.painter().circle_filled(
                                                            dr.center(),
                                                            3.2,
                                                            if self.status.is_connected {
                                                                Color32::from_rgb(52, 211, 153)
                                                            } else {
                                                                Color32::from_rgb(248, 113, 113)
                                                            },
                                                        );
                                                    },
                                                );
                                            },
                                        );
                                    });

                                ui.add_space(gap_v);

                                // -------------------------------------------------------------
                                // 2. 60 / 40 SPLIT GLASS STAGE
                                // -------------------------------------------------------------
                                ui.allocate_ui_with_layout(
                                    Vec2::new(stage_w, body_h),
                                    egui::Layout::left_to_right(Align::TOP),
                                    |ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(gap_h, 0.0);

                                        // LEFT 60%: Clean Single-Column Settings List Card (explicit top-down!)
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(left_w, body_h),
                                            egui::Layout::top_down(Align::LEFT),
                                            |ui| {
                                                egui::Frame::NONE
                                                    .fill(fill)
                                                    .stroke(Stroke::new(
                                                        1.2_f32,
                                                        Color32::from_rgba_unmultiplied(
                                                            255, 255, 255, 42,
                                                        ),
                                                    ))
                                                    .corner_radius(CornerRadius::same(18))
                                                    .inner_margin(egui::Margin::same(12))
                                                    .show(ui, |ui| {
                                                        let list_inner_w = left_w - 24.0;
                                                        let list_inner_h = body_h - 24.0;
                                                        ui.set_min_size(Vec2::new(
                                                            list_inner_w,
                                                            list_inner_h,
                                                        ));
                                                        ui.allocate_ui_with_layout(
                                                            Vec2::new(list_inner_w, list_inner_h),
                                                            egui::Layout::top_down(Align::LEFT),
                                                            |ui| {
                                                                ui.set_min_height(list_inner_h);
                                                                ui.spacing_mut().item_spacing =
                                                                    Vec2::new(6.0, 0.0);

                                                                // Section heading bar
                                                                ui.horizontal(|ui| {
                                                                    let (bar_r, _) = ui
                                                                        .allocate_exact_size(
                                                                            Vec2::new(3.5, 14.0),
                                                                            Sense::hover(),
                                                                        );
                                                                    ui.painter().rect_filled(
                                                                        bar_r,
                                                                        CornerRadius::same(2),
                                                                        accent,
                                                                    );
                                                                    ui.label(
                                                                        RichText::new(
                                                                            TABS[tab]
                                                                                .0
                                                                                .to_uppercase(),
                                                                        )
                                                                        .font(FontId::proportional(
                                                                            11.0,
                                                                        ))
                                                                        .strong()
                                                                        .color(accent),
                                                                    );
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "· {} items",
                                                                            rows.len()
                                                                        ))
                                                                        .font(FontId::proportional(
                                                                            10.5,
                                                                        ))
                                                                        .color(Color32::from_rgb(
                                                                            152, 170, 198,
                                                                        )),
                                                                    );
                                                                    ui.with_layout(
                                                                        egui::Layout::right_to_left(
                                                                            Align::Center,
                                                                        ),
                                                                        |ui| {
                                                                            ui.label(
                                                                                RichText::new(
                                                                                    "UP Tabs  ·  RIGHT Tools",
                                                                                )
                                                                                .font(
                                                                                    FontId::proportional(
                                                                                        10.0,
                                                                                    ),
                                                                                )
                                                                                .color(
                                                                                    Color32::from_rgb(
                                                                                        138, 156,
                                                                                        184,
                                                                                    ),
                                                                                ),
                                                                            );
                                                                        },
                                                                    );
                                                                });
                                                                ui.add_space(8.0);

                                                                ScrollArea::vertical()
                                                                    .id_salt((
                                                                        "cinema_settings_list",
                                                                        tab,
                                                                    ))
                                                                    .max_height(
                                                                        list_inner_h - 26.0,
                                                                    )
                                                                    .auto_shrink([false, false])
                                                                    .show(ui, |ui| {
                                                                        let row_w =
                                                                            ui.available_width();
                                                                        for (idx, row) in
                                                                            rows.iter().enumerate()
                                                                        {
                                                                            let focused =
                                                                                self.settings_zone
                                                                                    == SettingsZone::List
                                                                                    && self.modal_focus
                                                                                        == idx;
                                                                            let selected_dim =
                                                                                self.settings_zone
                                                                                    != SettingsZone::List
                                                                                    && self.modal_focus
                                                                                        == idx;
                                                                            let (rect, resp) = ui
                                                                                .allocate_exact_size(
                                                                                    Vec2::new(
                                                                                        row_w, 45.0,
                                                                                    ),
                                                                                    Sense::click(),
                                                                                );
                                                                            let p = ui.painter();

                                                                            p.rect_filled(
                                                                                rect,
                                                                                CornerRadius::same(
                                                                                    11,
                                                                                ),
                                                                                if focused {
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        accent.r(),
                                                                                        accent.g(),
                                                                                        accent.b(),
                                                                                        46,
                                                                                    )
                                                                                } else if selected_dim {
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        accent.r(),
                                                                                        accent.g(),
                                                                                        accent.b(),
                                                                                        22,
                                                                                    )
                                                                                } else {
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        255, 255,
                                                                                        255, 10,
                                                                                    )
                                                                                },
                                                                            );
                                                                            p.rect_stroke(
                                                                                rect,
                                                                                CornerRadius::same(
                                                                                    11,
                                                                                ),
                                                                                if focused {
                                                                                    Stroke::new(
                                                                                        1.8_f32,
                                                                                        accent,
                                                                                    )
                                                                                } else if selected_dim {
                                                                                    Stroke::new(
                                                                                        1.1_f32,
                                                                                        Color32::from_rgba_unmultiplied(
                                                                                            accent.r(),
                                                                                            accent.g(),
                                                                                            accent.b(),
                                                                                            100,
                                                                                        ),
                                                                                    )
                                                                                } else {
                                                                                    Stroke::new(
                                                                                        1.0_f32,
                                                                                        Color32::from_rgba_unmultiplied(
                                                                                            255, 255,
                                                                                            255, 18,
                                                                                        ),
                                                                                    )
                                                                                },
                                                                                egui::StrokeKind::Inside,
                                                                            );

                                                                            if focused {
                                                                                p.rect_filled(
                                                                                    Rect::from_center_size(
                                                                                        Pos2::new(
                                                                                            rect.left()
                                                                                                + 6.0,
                                                                                            rect.center()
                                                                                                .y,
                                                                                        ),
                                                                                        Vec2::new(
                                                                                            3.5,
                                                                                            24.0,
                                                                                        ),
                                                                                    ),
                                                                                    CornerRadius::same(
                                                                                        2,
                                                                                    ),
                                                                                    accent,
                                                                                );
                                                                            }

                                                                            let ic_c = Pos2::new(
                                                                                rect.left() + 26.0,
                                                                                rect.center().y,
                                                                            );
                                                                            let sc =
                                                                                Self::setting_icon_color(
                                                                                    row.icon_id,
                                                                                );
                                                                            p.circle_filled(
                                                                                ic_c,
                                                                                12.0,
                                                                                if focused {
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        255, 255,
                                                                                        255, 34,
                                                                                    )
                                                                                } else {
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        255, 255,
                                                                                        255, 16,
                                                                                    )
                                                                                },
                                                                            );
                                                                            Self::draw_setting_icon(
                                                                                p,
                                                                                ic_c,
                                                                                row.icon_id,
                                                                                sc,
                                                                            );

                                                                            p.text(
                                                                                Pos2::new(
                                                                                    rect.left()
                                                                                        + 48.0,
                                                                                    rect.center().y,
                                                                                ),
                                                                                Align2::LEFT_CENTER,
                                                                                row.label,
                                                                                FontId::proportional(
                                                                                    13.5,
                                                                                ),
                                                                                if focused {
                                                                                    Color32::WHITE
                                                                                } else {
                                                                                    Color32::from_rgb(
                                                                                        225, 234,
                                                                                        248,
                                                                                    )
                                                                                },
                                                                            );

                                                                            match row.kind {
                                                                                0 => {
                                                                                    let pr = Rect::from_center_size(
                                                                                        Pos2::new(
                                                                                            rect.right() - 32.0,
                                                                                            rect.center().y,
                                                                                        ),
                                                                                        Vec2::new(40.0, 21.0),
                                                                                    );
                                                                                    Self::draw_toggle_pill(
                                                                                        ctx,
                                                                                        p,
                                                                                        pr,
                                                                                        row.is_on,
                                                                                        focused,
                                                                                        accent,
                                                                                        tab * 32 + idx,
                                                                                    );
                                                                                }
                                                                                1 => {
                                                                                    let pw = (row.val.len() as f32 * 7.2 + 22.0)
                                                                                        .clamp(64.0, 148.0);
                                                                                    let pr = Rect::from_center_size(
                                                                                        Pos2::new(
                                                                                            rect.right() - 12.0 - pw * 0.5,
                                                                                            rect.center().y,
                                                                                        ),
                                                                                        Vec2::new(pw, 24.0),
                                                                                    );
                                                                                    p.rect_filled(
                                                                                        pr,
                                                                                        CornerRadius::same(8),
                                                                                        if focused {
                                                                                            Color32::from_rgba_unmultiplied(
                                                                                                accent.r(),
                                                                                                accent.g(),
                                                                                                accent.b(),
                                                                                                105,
                                                                                            )
                                                                                        } else {
                                                                                            Color32::from_rgba_unmultiplied(
                                                                                                255, 255, 255, 20,
                                                                                            )
                                                                                        },
                                                                                    );
                                                                                    p.rect_stroke(
                                                                                        pr,
                                                                                        CornerRadius::same(8),
                                                                                        if focused {
                                                                                            Stroke::new(1.2_f32, Color32::WHITE)
                                                                                        } else {
                                                                                            Stroke::new(
                                                                                                1.0_f32,
                                                                                                Color32::from_rgba_unmultiplied(
                                                                                                    255, 255, 255, 28,
                                                                                                ),
                                                                                            )
                                                                                        },
                                                                                        egui::StrokeKind::Inside,
                                                                                    );
                                                                                    p.text(
                                                                                        pr.center(),
                                                                                        Align2::CENTER_CENTER,
                                                                                        &row.val,
                                                                                        FontId::proportional(11.5),
                                                                                        Color32::WHITE,
                                                                                    );
                                                                                }
                                                                                _ => {
                                                                                    let ch_c = Pos2::new(
                                                                                        rect.right() - 20.0,
                                                                                        rect.center().y,
                                                                                    );
                                                                                    p.circle_filled(
                                                                                        ch_c,
                                                                                        9.5,
                                                                                        if focused {
                                                                                            Color32::from_rgba_unmultiplied(
                                                                                                accent.r(),
                                                                                                accent.g(),
                                                                                                accent.b(),
                                                                                                135,
                                                                                            )
                                                                                        } else {
                                                                                            Color32::from_rgba_unmultiplied(
                                                                                                accent.r(),
                                                                                                accent.g(),
                                                                                                accent.b(),
                                                                                                48,
                                                                                            )
                                                                                        },
                                                                                    );
                                                                                    p.add(egui::Shape::line(
                                                                                        vec![
                                                                                            ch_c + Vec2::new(-2.0, -3.5),
                                                                                            ch_c + Vec2::new(2.2, 0.0),
                                                                                            ch_c + Vec2::new(-2.0, 3.5),
                                                                                        ],
                                                                                        Stroke::new(
                                                                                            1.8_f32,
                                                                                            if focused { Color32::WHITE } else { accent },
                                                                                        ),
                                                                                    ));
                                                                                    p.text(
                                                                                        Pos2::new(
                                                                                            rect.right() - 37.0,
                                                                                            rect.center().y,
                                                                                        ),
                                                                                        Align2::RIGHT_CENTER,
                                                                                        &row.val,
                                                                                        FontId::proportional(11.5),
                                                                                        if focused {
                                                                                            Color32::WHITE
                                                                                        } else if row.is_on {
                                                                                            Color32::from_rgb(110, 231, 183)
                                                                                        } else {
                                                                                            Color32::from_rgb(176, 192, 218)
                                                                                        },
                                                                                    );
                                                                                }
                                                                            }

                                                                            if focused
                                                                                && self
                                                                                    .modal_focus_changed
                                                                            {
                                                                                resp.scroll_to_me(
                                                                                    Some(
                                                                                        Align::Center,
                                                                                    ),
                                                                                );
                                                                                self.modal_focus_changed =
                                                                                    false;
                                                                            }
                                                                            if resp.clicked() {
                                                                                self.settings_zone =
                                                                                    SettingsZone::List;
                                                                                self.modal_focus =
                                                                                    idx;
                                                                                activate_list =
                                                                                    Some((
                                                                                        tab, idx,
                                                                                    ));
                                                                            }
                                                                            ui.add_space(5.0);
                                                                        }
                                                                    });
                                                            },
                                                        );
                                                    });
                                            },
                                        );

                                        // RIGHT 40%: Live Preview & Quick Tools Stage (explicit top-down!)
                                        let right_fill = Color32::from_rgba_unmultiplied(
                                            fill.r().saturating_sub(4),
                                            fill.g().saturating_sub(4),
                                            fill.b().saturating_sub(2),
                                            fill.a().saturating_add(16),
                                        );
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(right_w, body_h),
                                            egui::Layout::top_down(Align::LEFT),
                                            |ui| {
                                                egui::Frame::NONE
                                                    .fill(right_fill)
                                                    .stroke(Stroke::new(
                                                        1.2_f32,
                                                        Color32::from_rgba_unmultiplied(
                                                            255, 255, 255, 42,
                                                        ),
                                                    ))
                                                    .corner_radius(CornerRadius::same(18))
                                                    .inner_margin(egui::Margin::same(14))
                                                    .show(ui, |ui| {
                                                        let inner_w = right_w - 28.0;
                                                        let inner_h = body_h - 28.0;
                                                        ui.set_min_size(Vec2::new(
                                                            inner_w, inner_h,
                                                        ));
                                                        ui.allocate_ui_with_layout(
                                                            Vec2::new(inner_w, inner_h),
                                                            egui::Layout::top_down(Align::LEFT),
                                                            |ui| {
                                                                ui.set_min_height(inner_h);
                                                                ui.spacing_mut().item_spacing =
                                                                    Vec2::new(6.0, 0.0);

                                                                let cur = &rows[self
                                                                    .modal_focus
                                                                    .min(rows.len() - 1)];

                                                                // Header bar: LIVE PREVIEW + contextual hint
                                                                ui.horizontal(|ui| {
                                                                    ui.label(
                                                                        RichText::new(
                                                                            "LIVE PREVIEW",
                                                                        )
                                                                        .font(FontId::proportional(
                                                                            10.5,
                                                                        ))
                                                                        .strong()
                                                                        .color(accent),
                                                                    );
                                                                    ui.with_layout(
                                                                        egui::Layout::right_to_left(
                                                                            Align::Center,
                                                                        ),
                                                                        |ui| {
                                                                            let hint = match cur.kind
                                                                            {
                                                                                0 => "OK Toggle",
                                                                                1 => "OK Cycle",
                                                                                _ => "OK Open",
                                                                            };
                                                                            ui.label(
                                                                                RichText::new(hint)
                                                                                    .font(
                                                                                        FontId::proportional(
                                                                                            10.0,
                                                                                        ),
                                                                                    )
                                                                                    .color(
                                                                                        Color32::from_rgb(
                                                                                            162,
                                                                                            180,
                                                                                            208,
                                                                                        ),
                                                                                    ),
                                                                            );
                                                                        },
                                                                    );
                                                                });
                                                                ui.add_space(6.0);

                                                                // Dynamic Clipped Vector Preview Canvas
                                                                let (preview_rect, _) = ui
                                                                    .allocate_exact_size(
                                                                        Vec2::new(inner_w, 162.0),
                                                                        Sense::hover(),
                                                                    );
                                                                let clip_p =
                                                                    ui.painter_at(preview_rect);
                                                                self.draw_settings_live_preview(
                                                                    ctx,
                                                                    &clip_p,
                                                                    preview_rect,
                                                                    tab,
                                                                    self.modal_focus,
                                                                    visible.len(),
                                                                );

                                                                ui.add_space(10.0);

                                                                // Context Info for Focused Item (expands cleanly so Quick Tools align flush with bottom of left card)
                                                                let info_h = (inner_h - 286.0)
                                                                    .max(66.0);
                                                                ui.allocate_ui_with_layout(
                                                                    Vec2::new(inner_w, info_h),
                                                                    egui::Layout::top_down(
                                                                        Align::LEFT,
                                                                    ),
                                                                    |ui| {
                                                                        ui.set_min_height(info_h);
                                                                        ui.horizontal(|ui| {
                                                                            let (ir, _) = ui
                                                                                .allocate_exact_size(
                                                                                    Vec2::splat(
                                                                                        22.0,
                                                                                    ),
                                                                                    Sense::hover(),
                                                                                );
                                                                            let sc = Self::setting_icon_color(
                                                                                cur.icon_id,
                                                                            );
                                                                            ui.painter()
                                                                                .circle_filled(
                                                                                    ir.center(),
                                                                                    11.0,
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        sc.r(),
                                                                                        sc.g(),
                                                                                        sc.b(),
                                                                                        36,
                                                                                    ),
                                                                                );
                                                                            Self::draw_setting_icon(
                                                                                ui.painter(),
                                                                                ir.center(),
                                                                                cur.icon_id,
                                                                                sc,
                                                                            );
                                                                            ui.label(
                                                                                RichText::new(
                                                                                    cur.label,
                                                                                )
                                                                                .font(
                                                                                    FontId::proportional(
                                                                                        14.5,
                                                                                    ),
                                                                                )
                                                                                .strong()
                                                                                .color(
                                                                                    Color32::WHITE,
                                                                                ),
                                                                            );
                                                                        });
                                                                        ui.add_space(4.0);
                                                                        ui.label(
                                                                            RichText::new(cur.desc)
                                                                                .font(
                                                                                    FontId::proportional(
                                                                                        11.5,
                                                                                    ),
                                                                                )
                                                                                .color(
                                                                                    Color32::from_rgb(
                                                                                        188, 204,
                                                                                        228,
                                                                                    ),
                                                                                ),
                                                                        );
                                                                    },
                                                                );

                                                                // Bottom Pinned Android TV Shortcuts & Boost RAM QuickBar
                                                                let (sep_r, _) = ui
                                                                    .allocate_exact_size(
                                                                        Vec2::new(inner_w, 1.0),
                                                                        Sense::hover(),
                                                                    );
                                                                ui.painter().rect_filled(
                                                                    sep_r,
                                                                    CornerRadius::ZERO,
                                                                    Color32::from_rgba_unmultiplied(
                                                                        255, 255, 255, 24,
                                                                    ),
                                                                );
                                                                ui.add_space(6.0);
                                                                ui.label(
                                                                    RichText::new(
                                                                        "ANDROID TV & QUICK TOOLS",
                                                                    )
                                                                    .font(FontId::proportional(9.5))
                                                                    .strong()
                                                                    .color(Color32::from_rgb(
                                                                        148, 166, 196,
                                                                    )),
                                                                );
                                                                ui.add_space(5.0);

                                                                let shortcuts = [
                                                                    ("Network", 200usize),
                                                                    ("Apps", 201usize),
                                                                    ("Display", 202usize),
                                                                    ("System", 204usize),
                                                                ];
                                                                let btn_gap = 6.0_f32;
                                                                let btn_w =
                                                                    (inner_w - btn_gap * 3.0) / 4.0;
                                                                ui.horizontal(|ui| {
                                                                    ui.spacing_mut()
                                                                        .item_spacing
                                                                        .x = btn_gap;
                                                                    for (c, (lbl, ic)) in
                                                                        shortcuts.iter().enumerate()
                                                                    {
                                                                        let f = self.settings_zone
                                                                            == SettingsZone::QuickBar
                                                                            && self
                                                                                .settings_sys_col
                                                                                == c;
                                                                        let (br, bresp) = ui
                                                                            .allocate_exact_size(
                                                                                Vec2::new(
                                                                                    btn_w, 29.0,
                                                                                ),
                                                                                Sense::click(),
                                                                            );
                                                                        let bp = ui.painter();
                                                                        bp.rect_filled(
                                                                            br,
                                                                            CornerRadius::same(8),
                                                                            if f {
                                                                                Color32::from_rgba_unmultiplied(
                                                                                    accent.r(),
                                                                                    accent.g(),
                                                                                    accent.b(),
                                                                                    98,
                                                                                )
                                                                            } else {
                                                                                Color32::from_rgba_unmultiplied(
                                                                                    255, 255, 255,
                                                                                    15,
                                                                                )
                                                                            },
                                                                        );
                                                                        bp.rect_stroke(
                                                                            br,
                                                                            CornerRadius::same(8),
                                                                            if f {
                                                                                Stroke::new(
                                                                                    1.8_f32,
                                                                                    Color32::WHITE,
                                                                                )
                                                                            } else {
                                                                                Stroke::new(
                                                                                    1.0_f32,
                                                                                    Color32::from_rgba_unmultiplied(
                                                                                        255, 255,
                                                                                        255, 24,
                                                                                    ),
                                                                                )
                                                                            },
                                                                            egui::StrokeKind::Inside,
                                                                        );
                                                                        Self::draw_setting_icon(
                                                                            bp,
                                                                            Pos2::new(
                                                                                br.left() + 14.0,
                                                                                br.center().y,
                                                                            ),
                                                                            *ic,
                                                                            Color32::WHITE,
                                                                        );
                                                                        bp.text(
                                                                            Pos2::new(
                                                                                br.left() + 26.0,
                                                                                br.center().y,
                                                                            ),
                                                                            Align2::LEFT_CENTER,
                                                                            *lbl,
                                                                            FontId::proportional(
                                                                                10.5,
                                                                            ),
                                                                            Color32::WHITE,
                                                                        );
                                                                        if bresp.clicked() {
                                                                            self.settings_zone =
                                                                                SettingsZone::QuickBar;
                                                                            self.settings_sys_col =
                                                                                c;
                                                                            activate_quick =
                                                                                Some(c);
                                                                        }
                                                                    }
                                                                });

                                                                ui.add_space(6.0);

                                                                // Full-width Boost RAM Pill (QuickBar index 4)
                                                                let boost_f = self.settings_zone
                                                                    == SettingsZone::QuickBar
                                                                    && self.settings_sys_col == 4;
                                                                let (rr, rresp) = ui
                                                                    .allocate_exact_size(
                                                                        Vec2::new(inner_w, 30.0),
                                                                        Sense::click(),
                                                                    );
                                                                let rp = ui.painter();
                                                                rp.rect_filled(
                                                                    rr,
                                                                    CornerRadius::same(9),
                                                                    if boost_f {
                                                                        Color32::from_rgba_unmultiplied(
                                                                            accent.r(),
                                                                            accent.g(),
                                                                            accent.b(),
                                                                            110,
                                                                        )
                                                                    } else {
                                                                        Color32::from_rgba_unmultiplied(
                                                                            accent.r(),
                                                                            accent.g(),
                                                                            accent.b(),
                                                                            32,
                                                                        )
                                                                    },
                                                                );
                                                                rp.rect_stroke(
                                                                    rr,
                                                                    CornerRadius::same(9),
                                                                    if boost_f {
                                                                        Stroke::new(
                                                                            1.8_f32,
                                                                            Color32::WHITE,
                                                                        )
                                                                    } else {
                                                                        Stroke::new(
                                                                            1.0_f32,
                                                                            Color32::from_rgba_unmultiplied(
                                                                                accent.r(),
                                                                                accent.g(),
                                                                                accent.b(),
                                                                                110,
                                                                            ),
                                                                        )
                                                                    },
                                                                    egui::StrokeKind::Inside,
                                                                );
                                                                Self::draw_setting_icon(
                                                                    rp,
                                                                    Pos2::new(
                                                                        rr.left() + 18.0,
                                                                        rr.center().y,
                                                                    ),
                                                                    101,
                                                                    Color32::WHITE,
                                                                );
                                                                rp.text(
                                                                    Pos2::new(
                                                                        rr.left() + 34.0,
                                                                        rr.center().y,
                                                                    ),
                                                                    Align2::LEFT_CENTER,
                                                                    format!(
                                                                        "Boost RAM  ·  {} / {} MB free",
                                                                        self.status.ram_free_mb,
                                                                        self.status.ram_total_mb
                                                                    ),
                                                                    FontId::proportional(11.5),
                                                                    Color32::WHITE,
                                                                );
                                                                if rresp.clicked() {
                                                                    self.settings_zone =
                                                                        SettingsZone::QuickBar;
                                                                    self.settings_sys_col = 4;
                                                                    activate_quick = Some(4);
                                                                }
                                                            },
                                                        );
                                                    });
                                            },
                                        );
                                    },
                                );
                            },
                        );
                    });

                // Apply mouse tab / close clicks
                if clicked_close {
                    self.close_modal_step();
                    return;
                }
                if let Some(t_idx) = clicked_tab {
                    self.settings_tab = t_idx;
                    self.settings_ribbon_focus = t_idx;
                    self.settings_zone = SettingsZone::List;
                    self.modal_focus = 0;
                    self.modal_focus_changed = true;
                }

                // Execute QuickBar action
                if let Some(q_idx) = activate_quick {
                    match q_idx {
                        0 => bridge::open_system_settings("network"),
                        1 => bridge::open_system_settings("apps"),
                        2 => bridge::open_system_settings("display"),
                        3 => bridge::open_system_settings("main"),
                        _ => self.spawn_clear_ram(ctx.clone()),
                    }
                }

                // Execute Selected Setting Action
                if let Some((t_idx, r_idx)) = activate_list {
                    match (t_idx, r_idx) {
                        // Tab 0: Appearance
                        (0, 0) => self.open_modal(ActiveModal::Theme),
                        (0, 1) => {
                            self.config.layout_style = match self.config.layout_style {
                                LayoutStyle::Zenith => LayoutStyle::Classic,
                                LayoutStyle::Classic => LayoutStyle::Zenith,
                            };
                            self.save_config();
                            self.show_toast(format!(
                                "Switched to {}",
                                self.config.layout_style.label()
                            ));
                        }
                        (0, 2) => {
                            self.config.screensaver_style = self.config.screensaver_style.next();
                            self.save_config();
                            self.show_toast(format!(
                                "Screensaver Style: {}",
                                self.config.screensaver_style.label()
                            ));
                        }
                        (0, 3) => {
                            self.config.ambient_timeout_secs =
                                match self.config.ambient_timeout_secs {
                                    0 => 60,
                                    60 => 180,
                                    180 => 300,
                                    _ => 0,
                                };
                            self.save_config();
                        }
                        (0, 4) => {
                            self.config.icon_size = match self.config.icon_size {
                                IconSize::Compact => IconSize::Standard,
                                IconSize::Standard => IconSize::Large,
                                IconSize::Large => IconSize::Compact,
                            };
                            self.save_config();
                        }
                        (0, 5) => {
                            self.config.show_header = !self.config.show_header;
                            self.save_config();
                        }
                        (0, 6) => {
                            self.config.show_labels = !self.config.show_labels;
                            self.save_config();
                        }
                        (0, 7) => {
                            self.config.auto_night_dim = !self.config.auto_night_dim;
                            self.save_config();
                        }
                        (0, 8) => {
                            self.config.lightweight_mode = !self.config.lightweight_mode;
                            let tol = if self.config.lightweight_mode { 0.6 } else { 0.1 };
                            ctx.options_mut(|o| {
                                o.tessellation_options.bezier_tolerance = tol;
                            });
                            self.invalidate_icon_cache();
                            self.wallpaper_tex = None;
                            self.wallpaper_loading = None;
                            self.save_config();
                            self.ensure_wallpaper(ctx.clone());
                            self.show_toast(if self.config.lightweight_mode {
                                "Lightweight Mode ON (low CPU/VRAM)"
                            } else {
                                "Full 4K Quality Mode ON"
                            });
                        }
                        (0, 9) => {
                            self.config.allow_vrr = !self.config.allow_vrr;
                            bridge::set_vrr_enabled(self.config.allow_vrr);
                            self.last_vrr_vote_hz = -1.0;
                            self.display_hz = bridge::get_refresh_rate();
                            self.max_display_hz = bridge::get_max_refresh_rate().max(self.display_hz);
                            self.vrr_supported = bridge::is_vrr_supported();
                            self.save_config();
                            self.show_toast(if self.config.allow_vrr {
                                if self.vrr_supported {
                                    "VRR Adaptive Refresh Enabled"
                                } else {
                                    "VRR Enabled (Panel reports fixed Hz)"
                                }
                            } else {
                                "Fixed Max Refresh Rate Locked"
                            });
                        }
                        (0, 10) => {
                            self.config.auto_bg_fps = !self.config.auto_bg_fps;
                            self.adaptive_bg_tier = 0;
                            self.last_tier_change_at = Instant::now();
                            self.save_config();
                            self.show_toast(if self.config.auto_bg_fps {
                                "Auto Background Frame Rate ON"
                            } else {
                                "Background Frame Rate: Max Panel Hz"
                            });
                        }
                        // Tab 1: Weather & HUD
                        (1, 0) => {
                            self.config.show_weather = !self.config.show_weather;
                            self.save_config();
                        }
                        (1, 1) => self.open_modal(ActiveModal::WeatherCity),
                        (1, 2) => {
                            self.config.clock_24h = !self.config.clock_24h;
                            self.cached_sec = u32::MAX;
                            self.save_config();
                        }
                        (1, 3) => {
                            self.config.show_status_pill = !self.config.show_status_pill;
                            self.save_config();
                        }
                        (1, 4) => {
                            self.config.show_now_playing = !self.config.show_now_playing;
                            self.save_config();
                        }
                        (1, 5) => self.open_modal(ActiveModal::Overlay),
                        (1, 6) => {
                            self.config.weather_fx_overlay = !self.config.weather_fx_overlay;
                            self.save_config();
                            self.show_toast(if self.config.weather_fx_overlay {
                                "Realistic Weather FX Overlay ON"
                            } else {
                                "Realistic Weather FX Overlay OFF"
                            });
                        }
                        // Tab 2: Apps
                        (2, 0) => {
                            self.config.sort_order = match self.config.sort_order {
                                SortOrder::Alpha => SortOrder::Recent,
                                SortOrder::Recent => SortOrder::Alpha,
                            };
                            self.save_config();
                        }
                        (2, 1) => {
                            self.active_folder_idx = None;
                            self.open_modal(ActiveModal::Folders);
                        }
                        (2, 2) => {
                            self.config.show_mobile_apps = !self.config.show_mobile_apps;
                            self.save_config();
                        }
                        (2, 3) => {
                            self.config.show_system_apps = !self.config.show_system_apps;
                            self.save_config();
                        }
                        (2, 4) => {
                            self.config.auto_clear_ram_on_home =
                                !self.config.auto_clear_ram_on_home;
                            self.save_config();
                        }
                        (2, 5) => {
                            self.config.hidden_apps.clear();
                            self.save_config();
                            self.show_toast("Restored all hidden apps");
                        }
                        // Tab 3: System
                        (3, 0) => self.open_modal(ActiveModal::StartupOptions),
                        (3, 1) => {
                            let ok = bridge::open_home_settings();
                            if !ok {
                                self.show_toast("Open Android Settings → Apps → Default Home");
                            }
                        }
                        (3, 2) => self.open_modal(ActiveModal::PowerMenu),
                        (3, 3) => {
                            self.local_ip = bridge::get_local_ip();
                            bridge::refresh_google_cast_discovery();
                            self.spawn_refresh_cast_env(ctx.clone());
                            self.open_modal(ActiveModal::CastHub);
                        }
                        (3, 4) => {
                            self.local_ip = bridge::get_local_ip();
                            self.open_modal(ActiveModal::PhoneCompanion);
                        }
                        (3, 5) => self.open_modal(ActiveModal::Backup),
                        (3, 6) => {
                            self.open_modal(ActiveModal::Updater);
                            if matches!(
                                self.updater_state,
                                UpdaterState::Idle | UpdaterState::Error(_)
                            ) {
                                self.spawn_check_update(ctx.clone(), false);
                            }
                        }
                        (3, 7) => self.open_modal(ActiveModal::Donate),
                        _ => {}
                    }
                }
            }

            ActiveModal::Search => {
                let q = self.search_query.to_lowercase();
                let matches: Vec<TvAppInfo> = visible
                    .iter()
                    .filter(|a| {
                        q.is_empty()
                            || a.label.to_lowercase().contains(&q)
                            || a.package_name.to_lowercase().contains(&q)
                    })
                    .cloned()
                    .collect();

                let mut launch_pkg: Option<String> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) && !matches.is_empty() {
                            self.modal_focus = (self.modal_focus + 1).min(matches.len() - 1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus = self.modal_focus.saturating_sub(1);
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter) {
                            if let Some(a) = matches.get(self.modal_focus) {
                                launch_pkg = Some(a.package_name.clone());
                            }
                        }
                    });
                }
                if let Some(pkg) = launch_pkg {
                    self.modal = ActiveModal::None;
                    self.launch_app(&pkg);
                    return;
                }

                self.draw_modal_shell(ctx, "Search Apps", 680.0, 420.0, |this, ui, ctx| {
                    let accent = this.config.accent();
                    ui.horizontal(|ui| {
                        ui.label("Filter:");
                        ui.text_edit_singleline(&mut this.search_query);
                        if Self::modal_btn(ui, "Clear", false, false, accent) {
                            this.search_query.clear();
                            this.modal_focus = 0;
                            this.modal_focus_changed = true;
                        }
                    });
                    ui.add_space(10.0);

                    let full_w = ui.available_width();
                    for (idx, app) in matches.iter().take(24).enumerate() {
                        this.request_icon(&app.package_name, ctx);
                        let focused = !this.modal_close_focused && this.modal_focus == idx;
                        let fill = if focused {
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 85)
                        } else {
                            Color32::from_rgba_unmultiplied(255, 255, 255, 14)
                        };
                        let stroke = if focused {
                            Stroke::new(2.0_f32, accent)
                        } else {
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24))
                        };
                        let (rect, resp) = ui.allocate_exact_size(Vec2::new(full_w, 38.0), Sense::click());
                        if focused && this.modal_focus_changed {
                            resp.scroll_to_me(Some(Align::Center));
                            this.modal_focus_changed = false;
                        }
                        let p = ui.painter();
                        p.rect_filled(rect, CornerRadius::same(10), fill);
                        p.rect_stroke(rect, CornerRadius::same(10), stroke, egui::StrokeKind::Inside);

                        let ic_c = Pos2::new(rect.left() + 22.0, rect.center().y);
                        if let Some(tex) = this.icon_textures.get(&app.package_name) {
                            p.image(
                                tex.id(),
                                Rect::from_center_size(ic_c, Vec2::splat(26.0)),
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            p.circle_filled(ic_c, 13.0, Color32::from_rgb(40, 50, 74));
                        }
                        let disp = this.display_label(app);
                        p.text(
                            Pos2::new(rect.left() + 44.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            format!("{disp}   ·   {}", app.package_name),
                            FontId::proportional(13.5),
                            Color32::WHITE,
                        );
                        if resp.clicked() {
                            let pkg = app.package_name.clone();
                            this.modal = ActiveModal::None;
                            this.launch_app(&pkg);
                        }
                        ui.add_space(5.0);
                    }
                });
            }

            ActiveModal::AppContext(pkg) => {
                let app_label = self
                    .apps
                    .iter()
                    .find(|a| a.package_name == pkg)
                    .map(|a| self.display_label(a))
                    .unwrap_or_else(|| pkg.clone());
                let is_fav = self.config.favorites.contains(&pkg);
                let cur_folder = self
                    .config
                    .app_folders
                    .iter()
                    .find(|f| f.packages.contains(&pkg))
                    .map(|f| f.name.as_str())
                    .unwrap_or("None");
                let folder_lbl = format!("Folder: {cur_folder}  (OK cycle)");

                let actions: Vec<(&str, String)> = vec![
                    ("open", "Open App".to_string()),
                    (
                        "pin",
                        if is_fav {
                            "Unpin from Favorites"
                        } else {
                            "Pin to Favorites"
                        }
                        .to_string(),
                    ),
                    ("folder", folder_lbl),
                    ("left", "Move App Left".to_string()),
                    ("right", "Move App Right".to_string()),
                    ("rename", "Rename App".to_string()),
                    ("hide", "Hide App".to_string()),
                    ("info", "Android App Info".to_string()),
                    ("force_stop", "Force Stop App".to_string()),
                    ("uninstall", "Uninstall App".to_string()),
                ];

                let mut chosen: Option<&str> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(actions.len() - 1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            chosen = Some(actions[self.modal_focus].0);
                        }
                    });
                }

                self.draw_modal_shell(
                    ctx,
                    &format!("App Options · {app_label}"),
                    430.0,
                    515.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.label(
                            RichText::new(&pkg)
                                .font(FontId::proportional(11.5))
                                .color(Color32::from_rgb(175, 192, 218)),
                        );
                        ui.add_space(8.0);

                        let full_w = ui.available_width();
                        for (idx, (id, label)) in actions.iter().enumerate() {
                            let focused = !this.modal_close_focused && this.modal_focus == idx;
                            let is_uninstall = *id == "uninstall";
                            let is_force_stop = *id == "force_stop";
                            let fill = if focused {
                                if is_uninstall {
                                    Color32::from_rgba_unmultiplied(239, 68, 68, 95)
                                } else if is_force_stop {
                                    Color32::from_rgba_unmultiplied(249, 115, 22, 92)
                                } else {
                                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 85)
                                }
                            } else if is_uninstall {
                                Color32::from_rgba_unmultiplied(239, 68, 68, 22)
                            } else if is_force_stop {
                                Color32::from_rgba_unmultiplied(249, 115, 22, 22)
                            } else {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                            };
                            let stroke = if focused {
                                if is_uninstall {
                                    Stroke::new(2.0_f32, Color32::from_rgb(248, 113, 113))
                                } else if is_force_stop {
                                    Stroke::new(2.0_f32, Color32::from_rgb(251, 146, 60))
                                } else {
                                    Stroke::new(2.0_f32, accent)
                                }
                            } else if is_uninstall {
                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(248, 113, 113, 70))
                            } else if is_force_stop {
                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(251, 146, 60, 70))
                            } else {
                                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 26))
                            };
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(full_w, 34.0), Sense::click());
                            if focused && this.modal_focus_changed {
                                resp.scroll_to_me(Some(egui::Align::Center));
                                this.modal_focus_changed = false;
                            }
                            let p = ui.painter();
                            p.rect_filled(rect, CornerRadius::same(10), fill);
                            p.rect_stroke(rect, CornerRadius::same(10), stroke, egui::StrokeKind::Inside);

                            let ic_c = Pos2::new(rect.left() + 22.0, rect.center().y);
                            let ic_col = if is_uninstall {
                                Color32::from_rgb(248, 113, 113)
                            } else if is_force_stop {
                                Color32::from_rgb(251, 146, 60)
                            } else if *id == "pin" {
                                Color32::from_rgb(250, 204, 21)
                            } else {
                                Color32::WHITE
                            };
                            Self::draw_action_icon(p, ic_c, id, ic_col);
                            let txt_col = if is_uninstall {
                                Color32::from_rgb(254, 202, 202)
                            } else if is_force_stop {
                                Color32::from_rgb(254, 215, 170)
                            } else {
                                Color32::WHITE
                            };
                            p.text(
                                Pos2::new(rect.left() + 42.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                label.as_str(),
                                FontId::proportional(14.0),
                                txt_col,
                            );
                            if resp.clicked() {
                                chosen = Some(*id);
                            }
                            ui.add_space(5.0);
                        }
                    },
                );

                if let Some(act) = chosen {
                    match act {
                        "open" => {
                            self.modal = ActiveModal::None;
                            self.launch_app(&pkg);
                        }
                        "pin" => {
                            self.toggle_favorite(&pkg);
                            self.modal = ActiveModal::None;
                        }
                        "folder" => {
                            const PRESETS: [&str; 4] = ["Streaming", "Live TV", "Games", "Tools"];
                            let cur_idx = self
                                .config
                                .app_folders
                                .iter()
                                .find(|f| f.packages.contains(&pkg))
                                .and_then(|f| PRESETS.iter().position(|n| *n == f.name));
                            for f in &mut self.config.app_folders {
                                f.packages.retain(|p| p != &pkg);
                            }
                            let next_name = match cur_idx {
                                None => Some(PRESETS[0]),
                                Some(i) if i + 1 < PRESETS.len() => Some(PRESETS[i + 1]),
                                _ => None,
                            };
                            if let Some(name) = next_name {
                                if let Some(f) =
                                    self.config.app_folders.iter_mut().find(|f| f.name == name)
                                {
                                    f.packages.push(pkg.clone());
                                } else {
                                    self.config.app_folders.push(AppFolder {
                                        name: name.to_string(),
                                        packages: vec![pkg.clone()],
                                    });
                                }
                                self.show_toast(format!("Added to {name} folder"));
                            } else {
                                self.show_toast("Removed from folder");
                            }
                            self.config.app_folders.retain(|f| !f.packages.is_empty());
                            self.save_config();
                        }
                        "left" => {
                            self.move_app_order(&pkg, -1);
                            self.show_toast("Moved left");
                        }
                        "right" => {
                            self.move_app_order(&pkg, 1);
                            self.show_toast("Moved right");
                        }
                        "rename" => {
                            self.rename_input = app_label;
                            self.open_modal(ActiveModal::RenameApp(pkg));
                        }
                        "hide" => {
                            self.hide_app(&pkg);
                            self.modal = ActiveModal::None;
                        }
                        "info" => {
                            bridge::open_app_info(&pkg);
                            self.modal = ActiveModal::None;
                        }
                        "force_stop" => {
                            let res = bridge::force_stop_app(&pkg);
                            self.modal = ActiveModal::None;
                            match res.as_str() {
                                "FORCED" | "KILLED" => {
                                    self.show_toast(format!("Force stopped {app_label}"));
                                }
                                "SETTINGS" => {
                                    self.show_toast(format!("Select Force stop for {app_label}"));
                                }
                                "SELF" => {
                                    self.show_toast("Cannot force stop active launcher");
                                }
                                _ => {
                                    self.show_toast(format!("Could not stop {app_label}"));
                                }
                            }
                        }
                        "uninstall" => {
                            self.pending_apps_refresh = true;
                            bridge::uninstall_app(&pkg);
                            self.modal = ActiveModal::None;
                        }
                        _ => {}
                    }
                }
            }

            ActiveModal::RenameApp(pkg) => {
                let mut action: Option<u8> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowLeft) {
                            self.modal_focus = self.modal_focus.saturating_sub(1);
                        } else if i.key_pressed(Key::ArrowRight) {
                            self.modal_focus = (self.modal_focus + 1).min(1);
                        } else if i.key_pressed(Key::Enter) {
                            action = Some(self.modal_focus as u8);
                        }
                    });
                }

                self.draw_modal_shell(ctx, "Rename App", 460.0, 220.0, |this, ui, _ctx| {
                    let accent = this.config.accent();
                    ui.label(
                        RichText::new("Custom display name (leave blank to reset):")
                            .font(FontId::proportional(13.0))
                            .color(Color32::from_rgb(205, 220, 240)),
                    );
                    ui.add_space(8.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut this.rename_input)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if Self::modal_btn(ui, "Save Name", true, this.modal_focus == 0, accent) {
                            action = Some(0);
                        }
                        if Self::modal_btn(ui, "Reset Default", false, this.modal_focus == 1, accent) {
                            action = Some(1);
                        }
                    });
                });

                if let Some(a) = action {
                    if a == 0 && !self.rename_input.trim().is_empty() {
                        self.config
                            .custom_labels
                            .insert(pkg, self.rename_input.trim().to_string());
                        self.save_config();
                        self.show_toast("Saved custom app name");
                    } else {
                        self.config.custom_labels.remove(&pkg);
                        self.save_config();
                        self.show_toast("Reset app name to default");
                    }
                    self.close_modal_step();
                }
            }

            ActiveModal::Updater => {
                let mut action: Option<u8> = None;
                let is_busy = matches!(
                    self.updater_state,
                    UpdaterState::Checking | UpdaterState::Downloading { .. }
                );
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowLeft) {
                            self.modal_focus = self.modal_focus.saturating_sub(1);
                        } else if i.key_pressed(Key::ArrowRight) {
                            self.modal_focus = (self.modal_focus + 1).min(1);
                        } else if i.key_pressed(Key::ArrowUp) {
                            self.modal_close_focused = true;
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            action = Some(self.modal_focus as u8);
                        }
                    });
                }

                if is_busy {
                    ctx.request_repaint();
                }

                let state_snapshot = self.updater_state.clone();
                let current_ver = self.app_version.clone();

                self.draw_modal_shell(
                    ctx,
                    "Internal Updater  ·  GitHub Releases",
                    680.0,
                    405.0,
                    |this, ui, ctx| {
                        let accent = this.config.accent();
                        let t = this.start_time.elapsed().as_secs_f32();

                        // Header card: installed version + GitHub repo
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 12))
                            .stroke(Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                            ))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (ir, _) =
                                        ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        ir.center(),
                                        15.0,
                                        Color32::from_rgba_unmultiplied(
                                            accent.r(),
                                            accent.g(),
                                            accent.b(),
                                            46,
                                        ),
                                    );
                                    Self::draw_setting_icon(ui.painter(), ir.center(), 13, accent);
                                    ui.add_space(6.0);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new("Manticore Rust Launcher")
                                                .font(FontId::proportional(15.0))
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "Installed v{}  ·  github.com/{}",
                                                current_ver,
                                                updater::GITHUB_REPO
                                            ))
                                            .font(FontId::proportional(11.5))
                                            .color(Color32::from_rgb(175, 192, 218)),
                                        );
                                    });
                                });
                            });

                        ui.add_space(10.0);

                        // Main status panel
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(10, 14, 24, 155))
                            .stroke(Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 22),
                            ))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.set_min_height(130.0);

                                match &state_snapshot {
                                    UpdaterState::Idle | UpdaterState::Checking => {
                                        ui.add_space(18.0);
                                        ui.vertical_centered(|ui| {
                                            let (sr, _) = ui.allocate_exact_size(
                                                Vec2::splat(34.0),
                                                Sense::hover(),
                                            );
                                            let p = ui.painter();
                                            let c = sr.center();
                                            p.circle_stroke(
                                                c,
                                                13.0,
                                                Stroke::new(
                                                    2.5_f32,
                                                    Color32::from_rgba_unmultiplied(
                                                        255, 255, 255, 28,
                                                    ),
                                                ),
                                            );
                                            let start_a = t * 5.2;
                                            let mut arc = Vec::with_capacity(14);
                                            for k in 0..=12 {
                                                let a = start_a + (k as f32 / 12.0) * 2.4;
                                                arc.push(c + Vec2::new(a.cos() * 13.0, a.sin() * 13.0));
                                            }
                                            p.add(egui::Shape::line(
                                                arc,
                                                Stroke::new(2.8_f32, accent),
                                            ));
                                            ui.add_space(10.0);
                                            ui.label(
                                                RichText::new("Checking GitHub Releases...")
                                                    .font(FontId::proportional(14.5))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                        });
                                    }

                                    UpdaterState::UpToDate { latest } => {
                                        let ok_c = Color32::from_rgb(52, 211, 153);
                                        ui.add_space(12.0);
                                        ui.vertical_centered(|ui| {
                                            let (cr, _) = ui.allocate_exact_size(
                                                Vec2::splat(36.0),
                                                Sense::hover(),
                                            );
                                            let p = ui.painter();
                                            let c = cr.center();
                                            p.circle_filled(
                                                c,
                                                17.0,
                                                Color32::from_rgba_unmultiplied(52, 211, 153, 40),
                                            );
                                            p.circle_stroke(c, 17.0, Stroke::new(1.8_f32, ok_c));
                                            p.add(egui::Shape::line(
                                                vec![
                                                    c + Vec2::new(-6.5, 0.5),
                                                    c + Vec2::new(-1.8, 5.0),
                                                    c + Vec2::new(7.0, -4.8),
                                                ],
                                                Stroke::new(2.5_f32, ok_c),
                                            ));
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new("You're up to date!")
                                                    .font(FontId::proportional(16.0))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.add_space(4.0);
                                            let detail = if let Some(l) = latest {
                                                format!(
                                                    "Installed v{current_ver} matches latest release v{l}."
                                                )
                                            } else {
                                                format!(
                                                    "Running v{current_ver}. Publish a GitHub Release with an .apk to push OTA updates."
                                                )
                                            };
                                            ui.label(
                                                RichText::new(detail)
                                                    .font(FontId::proportional(12.0))
                                                    .color(Color32::from_rgb(185, 202, 226)),
                                            );
                                        });
                                    }

                                    UpdaterState::Available(rel) => {
                                        ui.horizontal(|ui| {
                                            egui::Frame::NONE
                                                .fill(Color32::from_rgba_unmultiplied(
                                                    accent.r(),
                                                    accent.g(),
                                                    accent.b(),
                                                    65,
                                                ))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(egui::Margin::symmetric(10, 4))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "NEW  v{} → v{}",
                                                            current_ver, rel.version
                                                        ))
                                                        .font(FontId::proportional(12.0))
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                    );
                                                });
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}  ·  {}",
                                                    updater::format_mb(rel.apk_size),
                                                    if rel.published_date.is_empty() {
                                                        "Latest Release"
                                                    } else {
                                                        rel.published_date.as_str()
                                                    }
                                                ))
                                                .font(FontId::proportional(12.0))
                                                .color(Color32::from_rgb(180, 198, 224)),
                                            );
                                        });
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new(&rel.title)
                                                .font(FontId::proportional(14.5))
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.add_space(4.0);
                                        ScrollArea::vertical()
                                            .id_salt("updater_notes")
                                            .max_height(84.0)
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(&rel.notes)
                                                        .font(FontId::proportional(12.0))
                                                        .color(Color32::from_rgb(205, 218, 238)),
                                                );
                                            });
                                    }

                                    UpdaterState::Downloading {
                                        release,
                                        downloaded,
                                        total,
                                    } => {
                                        let ratio = if *total > 0 {
                                            (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                                        } else {
                                            0.0
                                        };
                                        let pct = (ratio * 100.0).round() as u32;
                                        ui.add_space(16.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Downloading v{} ({})...",
                                                release.version, release.apk_name
                                            ))
                                            .font(FontId::proportional(14.0))
                                            .strong()
                                            .color(Color32::WHITE),
                                        );
                                        ui.add_space(10.0);
                                        let (bar_r, _) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), 14.0),
                                            Sense::hover(),
                                        );
                                        let p = ui.painter();
                                        p.rect_filled(
                                            bar_r,
                                            CornerRadius::same(7),
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                                        );
                                        let mut fill_r = bar_r;
                                        fill_r.set_width((bar_r.width() * ratio).max(10.0));
                                        p.rect_filled(fill_r, CornerRadius::same(7), accent);
                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} / {}",
                                                    updater::format_mb(*downloaded),
                                                    updater::format_mb(*total)
                                                ))
                                                .font(FontId::proportional(12.5))
                                                .color(Color32::from_rgb(190, 206, 230)),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(format!("{pct}%"))
                                                            .font(FontId::proportional(13.5))
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    );
                                                },
                                            );
                                        });
                                        ctx.request_repaint();
                                    }

                                    UpdaterState::ReadyToInstall { release, .. } => {
                                        ui.add_space(16.0);
                                        ui.vertical_centered(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "✓ v{} Downloaded & Verified",
                                                    release.version
                                                ))
                                                .font(FontId::proportional(15.5))
                                                .strong()
                                                .color(Color32::from_rgb(52, 211, 153)),
                                            );
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(
                                                    "Confirm the Android TV system prompt to finish updating, or press 'Install Update' below.",
                                                )
                                                .font(FontId::proportional(12.0))
                                                .color(Color32::from_rgb(200, 214, 236)),
                                            );
                                        });
                                    }

                                    UpdaterState::NeedPermission { release, .. } => {
                                        ui.add_space(14.0);
                                        ui.vertical_centered(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Permission Needed to Install v{}",
                                                    release.version
                                                ))
                                                .font(FontId::proportional(15.0))
                                                .strong()
                                                .color(Color32::from_rgb(251, 191, 36)),
                                            );
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(
                                                    "Enable 'Install unknown apps' for Manticore Rust Launcher in Android TV Settings, then press 'Install Update'.",
                                                )
                                                .font(FontId::proportional(12.0))
                                                .color(Color32::from_rgb(210, 222, 240)),
                                            );
                                        });
                                    }

                                    UpdaterState::Error(err) => {
                                        ui.add_space(16.0);
                                        ui.vertical_centered(|ui| {
                                            ui.label(
                                                RichText::new("Update Notice")
                                                    .font(FontId::proportional(15.0))
                                                    .strong()
                                                    .color(Color32::from_rgb(248, 113, 113)),
                                            );
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(err)
                                                    .font(FontId::proportional(12.0))
                                                    .color(Color32::from_rgb(215, 225, 242)),
                                            );
                                        });
                                    }
                                }
                            });

                        ui.add_space(10.0);

                        let primary_lbl = match &state_snapshot {
                            UpdaterState::Available(_) => "Download & Install",
                            UpdaterState::Downloading { .. } => "Downloading...",
                            UpdaterState::ReadyToInstall { .. }
                            | UpdaterState::NeedPermission { .. } => "Install Update",
                            UpdaterState::Checking => "Checking...",
                            _ => "Check for Updates",
                        };
                        let secondary_lbl = match &state_snapshot {
                            UpdaterState::Available(_)
                            | UpdaterState::ReadyToInstall { .. }
                            | UpdaterState::NeedPermission { .. } => "Check Again",
                            _ => "Close",
                        };

                        ui.horizontal(|ui| {
                            if Self::modal_btn(
                                ui,
                                primary_lbl,
                                true,
                                this.modal_focus == 0,
                                accent,
                            ) {
                                action = Some(0);
                            }
                            ui.add_space(8.0);
                            if Self::modal_btn(
                                ui,
                                secondary_lbl,
                                false,
                                this.modal_focus == 1,
                                accent,
                            ) {
                                action = Some(1);
                            }
                        });
                    },
                );

                if let Some(a) = action {
                    match a {
                        0 => match self.updater_state.clone() {
                            UpdaterState::Available(rel) => {
                                self.spawn_download_update(ctx.clone(), rel);
                            }
                            UpdaterState::ReadyToInstall { release, apk_path }
                            | UpdaterState::NeedPermission { release, apk_path } => {
                                self.trigger_install_apk(release, apk_path);
                            }
                            UpdaterState::Checking | UpdaterState::Downloading { .. } => {}
                            _ => {
                                self.spawn_check_update(ctx.clone(), false);
                            }
                        },
                        1 => match self.updater_state {
                            UpdaterState::Available(_)
                            | UpdaterState::ReadyToInstall { .. }
                            | UpdaterState::NeedPermission { .. } => {
                                self.spawn_check_update(ctx.clone(), false);
                            }
                            _ => {
                                self.close_modal_step();
                            }
                        },
                        _ => {}
                    }
                }
            }

            ActiveModal::Overlay => {
                const ROW_COUNT: usize = 7;
                let mut trigger = false;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(ROW_COUNT - 1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter)
                            || i.key_pressed(Key::Space)
                            || i.key_pressed(Key::ArrowLeft)
                            || i.key_pressed(Key::ArrowRight)
                        {
                            trigger = true;
                        }
                    });
                }

                let apply_overlay_row = |this: &mut Self, idx: usize| {
                    match idx {
                        0 => this.config.show_fps_meter = !this.config.show_fps_meter,
                        1 => this.config.overlay_show_fps = !this.config.overlay_show_fps,
                        2 => this.config.overlay_show_hz = !this.config.overlay_show_hz,
                        3 => this.config.overlay_show_cpu = !this.config.overlay_show_cpu,
                        4 => this.config.overlay_show_gpu = !this.config.overlay_show_gpu,
                        5 => this.config.overlay_show_net = !this.config.overlay_show_net,
                        6 => this.config.overlay_show_ram = !this.config.overlay_show_ram,
                        _ => {}
                    }
                    this.fps_frame_count = 0;
                    this.fps_window_start = Instant::now();
                    this.save_config();
                    let res =
                        bridge::set_fps_overlay(this.config.show_fps_meter, this.config.overlay_flags());
                    this.fps_overlay_active = res == "ON";
                    if idx == 0 {
                        if this.config.show_fps_meter {
                            if res == "ON" {
                                this.show_toast("HUD Overlay ON (visible across all apps)");
                            } else if res == "NEED_PERMISSION" {
                                this.show_toast(
                                    "Allow 'Display over other apps' for cross-app HUD overlay",
                                );
                            }
                        } else {
                            this.show_toast("HUD Overlay OFF");
                        }
                    }
                };

                if trigger {
                    apply_overlay_row(self, self.modal_focus);
                }

                self.draw_modal_shell(
                    ctx,
                    "HUD Overlay  ·  Up/Down move · OK toggle · BACK Settings",
                    660.0,
                    440.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();

                        // Live Pill Preview
                        let mut preview_parts: Vec<String> = Vec::new();
                        if this.config.overlay_show_fps {
                            preview_parts.push(format!("{} FPS", this.fps_current.round() as u32));
                        }
                        if this.config.overlay_show_hz {
                            preview_parts.push(format!("{:.0}Hz", this.display_hz));
                        }
                        if this.config.overlay_show_cpu {
                            preview_parts.push("CPU 34%".to_string());
                        }
                        if this.config.overlay_show_gpu {
                            preview_parts.push("GPU 18%".to_string());
                        }
                        if this.config.overlay_show_net {
                            preview_parts.push("↓ 8.4 MB/s".to_string());
                        }
                        if this.config.overlay_show_ram {
                            preview_parts.push(format!("RAM {} MB", this.status.ram_free_mb));
                        }
                        let preview_txt = if !this.config.show_fps_meter {
                            "Overlay Disabled".to_string()
                        } else if preview_parts.is_empty() {
                            "All measurements hidden".to_string()
                        } else {
                            preview_parts.join("  ·  ")
                        };

                        ui.vertical_centered(|ui| {
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(12, 16, 28, 224))
                                .stroke(Stroke::new(
                                    1.2_f32,
                                    if this.config.show_fps_meter {
                                        accent
                                    } else {
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 36)
                                    },
                                ))
                                .corner_radius(CornerRadius::same(18))
                                .inner_margin(egui::Margin::symmetric(16, 7))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 7.0;
                                        let (dr, _) =
                                            ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                        ui.painter().circle_filled(
                                            dr.center(),
                                            3.6,
                                            if this.config.show_fps_meter {
                                                Color32::from_rgb(52, 211, 153)
                                            } else {
                                                Color32::from_rgb(120, 132, 154)
                                            },
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(preview_txt)
                                                    .font(FontId::proportional(12.5))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .extend(),
                                        );
                                    });
                                });
                        });

                        ui.add_space(12.0);

                        let items: [(&str, &str, bool, usize); ROW_COUNT] = [
                            (
                                "Cross-App HUD Overlay",
                                "Floating top-center pill over launcher & all apps",
                                this.config.show_fps_meter,
                                14,
                            ),
                            (
                                "Live FPS",
                                "Real-time frame rate counter",
                                this.config.overlay_show_fps,
                                14,
                            ),
                            (
                                "Screen Refresh Rate",
                                "Active TV display refresh rate (Hz)",
                                this.config.overlay_show_hz,
                                100,
                            ),
                            (
                                "CPU Usage",
                                "Live processor utilization (%)",
                                this.config.overlay_show_cpu,
                                101,
                            ),
                            (
                                "GPU Usage",
                                "Live graphics load / frame pressure (%)",
                                this.config.overlay_show_gpu,
                                202,
                            ),
                            (
                                "Network Activity",
                                "Live download & upload speed (KB/s · MB/s)",
                                this.config.overlay_show_net,
                                200,
                            ),
                            (
                                "Free Memory (RAM)",
                                "Available system RAM in MB",
                                this.config.overlay_show_ram,
                                102,
                            ),
                        ];

                        let mut clicked: Option<usize> = None;
                        for (idx, (title, sub, is_on, icon_id)) in items.iter().enumerate() {
                            let focused = this.modal_focus == idx;
                            let resp = egui::Frame::NONE
                                .fill(if focused {
                                    Color32::from_rgba_unmultiplied(
                                        accent.r(),
                                        accent.g(),
                                        accent.b(),
                                        44,
                                    )
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 10)
                                })
                                .stroke(if focused {
                                    Stroke::new(1.8_f32, accent)
                                } else {
                                    Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 18),
                                    )
                                })
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(egui::Margin::symmetric(14, 7))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let (ir, _) = ui.allocate_exact_size(
                                            Vec2::splat(26.0),
                                            Sense::hover(),
                                        );
                                        let sc = Self::setting_icon_color(*icon_id);
                                        ui.painter().circle_filled(
                                            ir.center(),
                                            12.5,
                                            if focused {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 32)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                                            },
                                        );
                                        Self::draw_setting_icon(ui.painter(), ir.center(), *icon_id, sc);
                                        ui.add_space(6.0);
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            ui.label(
                                                RichText::new(*title)
                                                    .font(FontId::proportional(13.5))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.label(
                                                RichText::new(*sub)
                                                    .font(FontId::proportional(10.5))
                                                    .color(Color32::from_rgb(172, 188, 214)),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(Align::Center),
                                            |ui| {
                                                egui::Frame::NONE
                                                    .fill(if *is_on {
                                                        Color32::from_rgba_unmultiplied(
                                                            52, 211, 153, 55,
                                                        )
                                                    } else {
                                                        Color32::from_rgba_unmultiplied(
                                                            255, 255, 255, 16,
                                                        )
                                                    })
                                                    .stroke(Stroke::new(
                                                        1.0_f32,
                                                        if *is_on {
                                                            Color32::from_rgb(52, 211, 153)
                                                        } else {
                                                            Color32::from_rgba_unmultiplied(
                                                                255, 255, 255, 36,
                                                            )
                                                        },
                                                    ))
                                                    .corner_radius(CornerRadius::same(8))
                                                    .inner_margin(egui::Margin::symmetric(12, 4))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(if *is_on {
                                                                "ON"
                                                            } else {
                                                                "OFF"
                                                            })
                                                            .font(FontId::proportional(11.5))
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                        );
                                                    });
                                            },
                                        );
                                    });
                                })
                                .response;
                            if focused && this.modal_focus_changed {
                                resp.scroll_to_me(Some(Align::Center));
                                this.modal_focus_changed = false;
                            }
                            if resp.clicked() {
                                this.modal_focus = idx;
                                clicked = Some(idx);
                            }
                            ui.add_space(5.0);
                        }

                        if let Some(c) = clicked {
                            apply_overlay_row(this, c);
                        }
                    },
                );
            }

            ActiveModal::Donate => {
                let mut action: Option<u8> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowLeft) {
                            self.modal_focus = self.modal_focus.saturating_sub(1);
                        } else if i.key_pressed(Key::ArrowRight) {
                            self.modal_focus = (self.modal_focus + 1).min(1);
                        } else if i.key_pressed(Key::ArrowUp) {
                            self.modal_close_focused = true;
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            action = Some(self.modal_focus as u8);
                        }
                    });
                }

                let coffee_gold = Color32::from_rgb(255, 221, 0);

                self.draw_modal_shell(
                    ctx,
                    "Buy Me a Coffee  ·  Support Manticore",
                    640.0,
                    365.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 22.0;

                            // Left: Crisp 4K vector QR code card (instant phone scan!)
                            egui::Frame::NONE
                                .fill(Color32::WHITE)
                                .stroke(Stroke::new(2.0_f32, coffee_gold))
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    let qr_px = 186.0;
                                    let (qr_rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(qr_px),
                                        Sense::hover(),
                                    );
                                    let p = ui.painter();
                                    if let Ok(code) = qrcode::QrCode::new(DONATE_URL.as_bytes()) {
                                        let width = code.width();
                                        let cell = qr_px / width as f32;
                                        for y in 0..width {
                                            for x in 0..width {
                                                if code[(x, y)] == qrcode::Color::Dark {
                                                    let min = Pos2::new(
                                                        qr_rect.left() + x as f32 * cell,
                                                        qr_rect.top() + y as f32 * cell,
                                                    );
                                                    let max = Pos2::new(
                                                        min.x + cell + 0.35,
                                                        min.y + cell + 0.35,
                                                    );
                                                    p.rect_filled(
                                                        Rect::from_min_max(min, max),
                                                        0.0,
                                                        Color32::from_rgb(14, 18, 28),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                });

                            // Right: Support card & D-Pad buttons
                            ui.vertical(|ui| {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let (ir, _) = ui.allocate_exact_size(
                                        Vec2::splat(30.0),
                                        Sense::hover(),
                                    );
                                    ui.painter().circle_filled(
                                        ir.center(),
                                        15.0,
                                        Color32::from_rgba_unmultiplied(255, 221, 0, 42),
                                    );
                                    Self::draw_setting_icon(
                                        ui.painter(),
                                        ir.center(),
                                        15,
                                        coffee_gold,
                                    );
                                    ui.label(
                                        RichText::new("Support Development")
                                            .font(FontId::proportional(17.5))
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                });
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "Enjoying Manticore Rust Launcher? Scan the QR code with your phone camera to support updates and new features via Buy Me a Coffee.",
                                    )
                                    .font(FontId::proportional(12.5))
                                    .color(Color32::from_rgb(200, 214, 236)),
                                );
                                ui.add_space(12.0);
                                egui::Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(255, 221, 0, 24))
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 221, 0, 110),
                                    ))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(egui::Margin::symmetric(12, 7))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new("buymeacoffee.com/burbsklopek")
                                                .font(FontId::proportional(13.0))
                                                .strong()
                                                .color(coffee_gold),
                                        );
                                    });
                                ui.add_space(18.0);
                                ui.horizontal(|ui| {
                                    if Self::modal_btn(
                                        ui,
                                        "Open in Browser",
                                        true,
                                        this.modal_focus == 0,
                                        accent,
                                    ) {
                                        action = Some(0);
                                    }
                                    ui.add_space(8.0);
                                    if Self::modal_btn(
                                        ui,
                                        "Back",
                                        false,
                                        this.modal_focus == 1,
                                        accent,
                                    ) {
                                        action = Some(1);
                                    }
                                });
                            });
                        });
                    },
                );

                if let Some(a) = action {
                    match a {
                        0 => {
                            if !bridge::open_url(DONATE_URL) {
                                self.show_toast("Scan the QR code with your phone camera");
                            }
                        }
                        _ => {
                            self.close_modal_step();
                        }
                    }
                }
            }

            ActiveModal::WeatherCity => {
                let count = WEATHER_CITY_PRESETS.len();
                let mut picked: Option<usize> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(count - 1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            picked = Some(self.modal_focus);
                        }
                    });
                }

                self.draw_modal_shell(
                    ctx,
                    "Weather Location  ·  OK select · Phone Companion for any city",
                    560.0,
                    410.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.label(
                            RichText::new(format!(
                                "Current: {}   (Open Phone Companion to search any custom city)",
                                this.config.weather_city
                            ))
                            .font(FontId::proportional(11.5))
                            .color(Color32::from_rgb(178, 196, 222)),
                        );
                        ui.add_space(10.0);
                        for (idx, (city, _, _)) in WEATHER_CITY_PRESETS.iter().enumerate() {
                            let focused = this.modal_focus == idx;
                            let active = this.config.weather_city == *city;
                            let w = ui.available_width();
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
                            let p = ui.painter();
                            p.rect_filled(
                                rect,
                                CornerRadius::same(10),
                                if focused {
                                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 65)
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                                },
                            );
                            p.rect_stroke(
                                rect,
                                CornerRadius::same(10),
                                if focused {
                                    Stroke::new(2.0_f32, accent)
                                } else {
                                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 20))
                                },
                                egui::StrokeKind::Inside,
                            );
                            p.text(
                                Pos2::new(rect.left() + 16.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                *city,
                                FontId::proportional(14.0),
                                Color32::WHITE,
                            );
                            if active {
                                p.text(
                                    Pos2::new(rect.right() - 16.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    "✓ Active",
                                    FontId::proportional(12.0),
                                    Color32::from_rgb(52, 211, 153),
                                );
                            }
                            if focused && this.modal_focus_changed {
                                resp.scroll_to_me(Some(Align::Center));
                                this.modal_focus_changed = false;
                            }
                            if resp.clicked() {
                                picked = Some(idx);
                            }
                            ui.add_space(5.0);
                        }
                    },
                );

                if let Some(idx) = picked {
                    let (name, lat, lon) = WEATHER_CITY_PRESETS[idx];
                    self.config.weather_city = name.to_string();
                    self.config.weather_lat = lat;
                    self.config.weather_lon = lon;
                    self.save_config();
                    self.spawn_load_weather(ctx.clone());
                    self.show_toast(format!("Weather set to {name}"));
                    self.close_modal_step();
                }
            }

            ActiveModal::Folders => {
                let folders = self.config.app_folders.clone();
                let mut open_folder: Option<usize> = None;
                let mut launch_pkg: Option<String> = None;

                if let Some(fi) = self.active_folder_idx {
                    if let Some(folder) = folders.get(fi) {
                        let f_apps: Vec<TvAppInfo> = folder
                            .packages
                            .iter()
                            .filter_map(|p| self.apps.iter().find(|a| &a.package_name == p).cloned())
                            .collect();
                        if allow_keys {
                            ctx.input(|i| {
                                if i.key_pressed(Key::ArrowDown) && !f_apps.is_empty() {
                                    self.modal_focus = (self.modal_focus + 1).min(f_apps.len() - 1);
                                    self.modal_focus_changed = true;
                                } else if i.key_pressed(Key::ArrowUp) {
                                    if self.modal_focus == 0 {
                                        self.modal_close_focused = true;
                                    } else {
                                        self.modal_focus -= 1;
                                        self.modal_focus_changed = true;
                                    }
                                } else if (i.key_pressed(Key::Enter) || i.key_pressed(Key::Space))
                                    && self.modal_focus < f_apps.len()
                                {
                                    launch_pkg = Some(f_apps[self.modal_focus].package_name.clone());
                                }
                            });
                        }
                        self.draw_modal_shell(
                            ctx,
                            &format!("Folder · {}  (OK launch · BACK close)", folder.name),
                            560.0,
                            380.0,
                            |this, ui, _ctx| {
                                let accent = this.config.accent();
                                for (idx, app) in f_apps.iter().enumerate() {
                                    let focused = !this.modal_close_focused && this.modal_focus == idx;
                                    let w = ui.available_width();
                                    let (rect, resp) =
                                        ui.allocate_exact_size(Vec2::new(w, 44.0), Sense::click());
                                    if focused && this.modal_focus_changed {
                                        resp.scroll_to_me(Some(Align::Center));
                                        this.modal_focus_changed = false;
                                    }
                                    let p = ui.painter();
                                    p.rect_filled(
                                        rect,
                                        CornerRadius::same(10),
                                        if focused {
                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 65)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                                        },
                                    );
                                    p.rect_stroke(
                                        rect,
                                        CornerRadius::same(10),
                                        if focused {
                                            Stroke::new(2.0_f32, accent)
                                        } else {
                                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 20))
                                        },
                                        egui::StrokeKind::Inside,
                                    );
                                    let ic_c = Pos2::new(rect.left() + 24.0, rect.center().y);
                                    if let Some(tex) = this.icon_textures.get(&app.package_name) {
                                        p.image(
                                            tex.id(),
                                            Rect::from_center_size(ic_c, Vec2::splat(28.0)),
                                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                            Color32::WHITE,
                                        );
                                    }
                                    p.text(
                                        Pos2::new(rect.left() + 48.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        this.display_label(app),
                                        FontId::proportional(14.5),
                                        Color32::WHITE,
                                    );
                                    if resp.clicked() {
                                        launch_pkg = Some(app.package_name.clone());
                                    }
                                    ui.add_space(6.0);
                                }
                            },
                        );
                    } else {
                        self.active_folder_idx = None;
                    }
                } else {
                    if allow_keys {
                        ctx.input(|i| {
                            if i.key_pressed(Key::ArrowDown) && !folders.is_empty() {
                                self.modal_focus = (self.modal_focus + 1).min(folders.len() - 1);
                                self.modal_focus_changed = true;
                            } else if i.key_pressed(Key::ArrowUp) {
                                if self.modal_focus == 0 {
                                    self.modal_close_focused = true;
                                } else {
                                    self.modal_focus -= 1;
                                    self.modal_focus_changed = true;
                                }
                            } else if (i.key_pressed(Key::Enter) || i.key_pressed(Key::Space))
                                && self.modal_focus < folders.len()
                            {
                                open_folder = Some(self.modal_focus);
                            }
                        });
                    }
                    self.draw_modal_shell(
                        ctx,
                        "App Folders  ·  Hold OK on any app to assign folders",
                        580.0,
                        360.0,
                        |this, ui, _ctx| {
                            let accent = this.config.accent();
                            if folders.is_empty() {
                                ui.add_space(40.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No folders created yet")
                                            .font(FontId::proportional(16.0))
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(
                                            "Hold OK on any app on Home → choose 'Folder' to group apps into Streaming, Live TV, Games, or Tools.",
                                        )
                                        .font(FontId::proportional(12.5))
                                        .color(Color32::from_rgb(185, 202, 226)),
                                    );
                                });
                            } else {
                                for (idx, f) in folders.iter().enumerate() {
                                    let focused = !this.modal_close_focused && this.modal_focus == idx;
                                    let w = ui.available_width();
                                    let (rect, resp) =
                                        ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::click());
                                    if focused && this.modal_focus_changed {
                                        resp.scroll_to_me(Some(Align::Center));
                                        this.modal_focus_changed = false;
                                    }
                                    let p = ui.painter();
                                    p.rect_filled(
                                        rect,
                                        CornerRadius::same(12),
                                        if focused {
                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 65)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 12)
                                        },
                                    );
                                    p.rect_stroke(
                                        rect,
                                        CornerRadius::same(12),
                                        if focused {
                                            Stroke::new(2.0_f32, accent)
                                        } else {
                                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22))
                                        },
                                        egui::StrokeKind::Inside,
                                    );
                                    p.text(
                                        Pos2::new(rect.left() + 16.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        &f.name,
                                        FontId::proportional(15.0),
                                        Color32::WHITE,
                                    );
                                    p.text(
                                        Pos2::new(rect.right() - 18.0, rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        format!("{} apps  ›", f.packages.len()),
                                        FontId::proportional(12.5),
                                        accent,
                                    );
                                    if resp.clicked() {
                                        open_folder = Some(idx);
                                    }
                                    ui.add_space(6.0);
                                }
                            }
                        },
                    );
                }

                if let Some(fi) = open_folder {
                    self.active_folder_idx = Some(fi);
                    self.modal_focus = 0;
                    self.modal_just_opened = true;
                }
                if let Some(pkg) = launch_pkg {
                    self.active_folder_idx = None;
                    self.modal = ActiveModal::None;
                    self.modal_stack.clear();
                    self.launch_app(&pkg);
                }
            }

            ActiveModal::PowerMenu => {
                let mut action: Option<usize> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(3);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            action = Some(self.modal_focus);
                        }
                    });
                }

                self.draw_modal_shell(
                    ctx,
                    "Power & Devices  ·  Bluetooth · Display · Ambient · Sleep",
                    560.0,
                    320.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        let rows = [
                            ("Bluetooth Audio & Devices", "Pair or switch headphones / soundbar", 200),
                            ("Display & HDMI Settings", "Picture mode, 4K resolution & HDR", 100),
                            ("Start Ambient Clock Now", "OLED-safe giant UK clock & live sky", 8),
                            ("TV Sleep / Daydream", "Launch Android TV system screensaver", 101),
                        ];
                        for (idx, (title, sub, ic)) in rows.iter().enumerate() {
                            let focused = this.modal_focus == idx;
                            let resp = egui::Frame::NONE
                                .fill(if focused {
                                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 52)
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                                })
                                .stroke(if focused {
                                    Stroke::new(2.0_f32, accent)
                                } else {
                                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 20))
                                })
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(egui::Margin::symmetric(14, 9))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                                        let sc = Self::setting_icon_color(*ic);
                                        ui.painter().circle_filled(
                                            ir.center(),
                                            12.5,
                                            if focused {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 32)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                                            },
                                        );
                                        Self::draw_setting_icon(ui.painter(), ir.center(), *ic, sc);
                                        ui.add_space(6.0);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(*title).font(FontId::proportional(14.0)).strong().color(Color32::WHITE));
                                            ui.label(RichText::new(*sub).font(FontId::proportional(11.0)).color(Color32::from_rgb(176, 194, 220)));
                                        });
                                    });
                                })
                                .response;
                            if focused && this.modal_focus_changed {
                                resp.scroll_to_me(Some(Align::Center));
                                this.modal_focus_changed = false;
                            }
                            if resp.clicked() {
                                action = Some(idx);
                            }
                            ui.add_space(6.0);
                        }
                    },
                );

                if let Some(a) = action {
                    match a {
                        0 => bridge::open_system_settings("bluetooth"),
                        1 => bridge::open_system_settings("display"),
                        2 => {
                            self.modal = ActiveModal::None;
                            self.modal_stack.clear();
                            self.ambient_active = true;
                        }
                        _ => bridge::trigger_sleep(),
                    }
                }
            }

            ActiveModal::SettingsQuickMenu => {
                let mut action: Option<usize> = None;
                if allow_keys {
                    ctx.input(|i| {
                        let ok_fresh = i.events.iter().any(|e| {
                            matches!(
                                e,
                                egui::Event::Key {
                                    key: Key::Enter | Key::Space,
                                    pressed: true,
                                    repeat: false,
                                    ..
                                }
                            )
                        });
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(2);
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                            }
                        } else if ok_fresh {
                            action = Some(self.modal_focus);
                        }
                    });
                }

                self.draw_modal_shell(
                    ctx,
                    "Settings Options",
                    500.0,
                    270.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        let rows = [
                            (
                                "Open Android TV Settings",
                                "Open your TV's native system settings",
                                999,
                            ),
                            (
                                "Manticore Launcher Settings",
                                "Layout, themes, weather, apps & updates",
                                0,
                            ),
                            (
                                "Cancel",
                                "Return to Home screen",
                                100,
                            ),
                        ];
                        for (idx, (title, sub, ic)) in rows.iter().enumerate() {
                            let focused = !this.modal_close_focused && this.modal_focus == idx;
                            let resp = egui::Frame::NONE
                                .fill(if focused {
                                    Color32::from_rgba_unmultiplied(
                                        accent.r(),
                                        accent.g(),
                                        accent.b(),
                                        56,
                                    )
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                                })
                                .stroke(if focused {
                                    Stroke::new(2.0_f32, accent)
                                } else {
                                    Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 20),
                                    )
                                })
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(egui::Margin::symmetric(14, 9))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let (ir, _) =
                                            ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                                        let sc = Self::setting_icon_color(*ic);
                                        ui.painter().circle_filled(
                                            ir.center(),
                                            12.5,
                                            if focused {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 32)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                                            },
                                        );
                                        if idx == 2 {
                                            let xs = Stroke::new(1.8_f32, Color32::from_rgb(176, 194, 220));
                                            ui.painter().line_segment(
                                                [
                                                    ir.center() + Vec2::new(-4.0, -4.0),
                                                    ir.center() + Vec2::new(4.0, 4.0),
                                                ],
                                                xs,
                                            );
                                            ui.painter().line_segment(
                                                [
                                                    ir.center() + Vec2::new(4.0, -4.0),
                                                    ir.center() + Vec2::new(-4.0, 4.0),
                                                ],
                                                xs,
                                            );
                                        } else {
                                            Self::draw_setting_icon(
                                                ui.painter(),
                                                ir.center(),
                                                *ic,
                                                sc,
                                            );
                                        }
                                        ui.add_space(6.0);
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(*title)
                                                    .font(FontId::proportional(14.0))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.label(
                                                RichText::new(*sub)
                                                    .font(FontId::proportional(11.0))
                                                    .color(Color32::from_rgb(176, 194, 220)),
                                            );
                                        });
                                    });
                                })
                                .response;
                            if resp.clicked() {
                                action = Some(idx);
                            }
                            ui.add_space(6.0);
                        }
                    },
                );

                if let Some(a) = action {
                    match a {
                        0 => {
                            self.modal = ActiveModal::None;
                            self.modal_stack.clear();
                            bridge::open_system_settings("main");
                        }
                        1 => {
                            self.modal = ActiveModal::None;
                            self.modal_stack.clear();
                            self.open_modal(ActiveModal::Settings);
                        }
                        _ => {
                            self.close_modal_step();
                        }
                    }
                }
            }

            ActiveModal::CastHub => {
                const ROW_COUNT: usize = 6;
                let mut action: Option<usize> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(ROW_COUNT - 1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter)
                            || i.key_pressed(Key::Space)
                            || i.key_pressed(Key::ArrowRight)
                            || i.key_pressed(Key::ArrowLeft)
                        {
                            action = Some(self.modal_focus);
                        }
                    });
                }

                let ap_snap = self.airplay.snapshot();
                let is_casting_now = self.cast_playback.active
                    || ap_snap.audio_active
                    || ap_snap.video_active
                    || ap_snap.photo_active;
                let cast_url = self.companion_url("#cast");
                let third_party_first = self.cast_env.third_party_cast_apps.first().cloned();
                let cast_env = self.cast_env.clone();
                let cast_pb = self.cast_playback.clone();

                self.draw_modal_shell(
                    ctx,
                    "AirPlay & Google Cast  ·  Wireless Receiver Hub",
                    820.0,
                    446.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.add_space(4.0);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 16.0;

                            // Left Column: 6 Interactive Glass Controls
                            ui.vertical(|ui| {
                                ui.set_width(430.0);
                                let row3_title = if let Some(app) = &third_party_first {
                                    format!("Launch {}", app.label)
                                } else {
                                    "Android TV Cast Settings".to_string()
                                };
                                let row3_sub = if third_party_first.is_some() {
                                    "Open installed AirPlay/Mirroring receiver app"
                                } else {
                                    "Open system Cast & Google Cast receiver settings"
                                };
                                let row3_val = if third_party_first.is_some() {
                                    "Open ›"
                                } else {
                                    "Settings ›"
                                };

                                let row4_title = if is_casting_now {
                                    "Stop Active Cast"
                                } else {
                                    "Rescan LAN Cast Devices"
                                };
                                let row4_sub = if is_casting_now {
                                    "End current AirPlay / Web Cast media session"
                                } else {
                                    "Discover Google Cast receivers on your Wi-Fi"
                                };
                                let row4_val = if is_casting_now { "Stop" } else { "Scan" };

                                let rows: [(String, String, String, usize); ROW_COUNT] = [
                                    (
                                        "AirPlay Receiver".to_string(),
                                        format!(
                                            "Classic AirPlay 1 Audio (:{AIRPLAY_AUDIO_PORT}) · iPhone/iPad/Mac Music & Audio"
                                        ),
                                        if this.config.airplay_enabled {
                                            format!("ON · :{AIRPLAY_AUDIO_PORT}")
                                        } else {
                                            "OFF".to_string()
                                        },
                                        16,
                                    ),
                                    (
                                        "AirPlay Device Name".to_string(),
                                        "Press OK to cycle the name shown on iPhone / iPad / Mac".to_string(),
                                        this.config.airplay_name.clone(),
                                        100,
                                    ),
                                    (
                                        "Google Cast Built-In".to_string(),
                                        if cast_env.google_cast_installed {
                                            format!(
                                                "{} · v{}",
                                                cast_env.google_cast_status,
                                                if cast_env.google_cast_version.is_empty() {
                                                    "system"
                                                } else {
                                                    &cast_env.google_cast_version
                                                }
                                            )
                                        } else {
                                            "System Chromecast receiver not detected".to_string()
                                        },
                                        if cast_env.google_cast_installed {
                                            format!("Ready · {}", cast_env.google_cast_friendly_name)
                                        } else {
                                            "Not Installed".to_string()
                                        },
                                        202,
                                    ),
                                    (row3_title, row3_sub.to_string(), row3_val.to_string(), 201),
                                    (row4_title.to_string(), row4_sub.to_string(), row4_val.to_string(), 7),
                                    (
                                        "Top-Bar Cast Icon".to_string(),
                                        "Show the AirPlay & Cast shortcut in the home top bar".to_string(),
                                        if this.config.cast_enabled {
                                            "ON".to_string()
                                        } else {
                                            "OFF".to_string()
                                        },
                                        0,
                                    ),
                                ];

                                for (idx, (title, sub, val, ic)) in rows.iter().enumerate() {
                                    let focused = this.modal_focus == idx;
                                    let resp = egui::Frame::NONE
                                        .fill(if focused {
                                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 48)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 10)
                                        })
                                        .stroke(if focused {
                                            Stroke::new(1.8_f32, accent)
                                        } else {
                                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 18))
                                        })
                                        .corner_radius(CornerRadius::same(11))
                                        .inner_margin(egui::Margin::symmetric(12, 7))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                let (ir, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                                                let sc = Self::setting_icon_color(*ic);
                                                ui.painter().circle_filled(
                                                    ir.center(),
                                                    11.5,
                                                    Color32::from_rgba_unmultiplied(
                                                        255,
                                                        255,
                                                        255,
                                                        if focused { 32 } else { 16 },
                                                    ),
                                                );
                                                Self::draw_setting_icon(ui.painter(), ir.center(), *ic, sc);
                                                ui.add_space(6.0);
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new(title)
                                                            .font(FontId::proportional(13.0))
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    );
                                                    ui.label(
                                                        RichText::new(sub)
                                                            .font(FontId::proportional(10.0))
                                                            .color(Color32::from_rgb(172, 188, 214)),
                                                    );
                                                });
                                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                                    egui::Frame::NONE
                                                        .fill(Color32::from_rgba_unmultiplied(
                                                            accent.r(),
                                                            accent.g(),
                                                            accent.b(),
                                                            if focused { 95 } else { 38 },
                                                        ))
                                                        .corner_radius(CornerRadius::same(8))
                                                        .inner_margin(egui::Margin::symmetric(8, 3))
                                                        .show(ui, |ui| {
                                                            ui.label(
                                                                RichText::new(val)
                                                                    .font(FontId::proportional(10.5))
                                                                    .strong()
                                                                    .color(Color32::WHITE),
                                                            );
                                                        });
                                                });
                                            });
                                        })
                                        .response;
                                    if focused && this.modal_focus_changed {
                                        resp.scroll_to_me(Some(Align::Center));
                                        this.modal_focus_changed = false;
                                    }
                                    if resp.clicked() {
                                        this.modal_focus = idx;
                                        action = Some(idx);
                                    }
                                    ui.add_space(5.0);
                                }
                            });

                            // Right Column: Live Receiver Cards & Instant Web Cast QR
                            ui.vertical(|ui| {
                                ui.set_width(334.0);

                                // 1. AirPlay Receiver Live Card
                                let ap_badge_txt = if ap_snap.audio_active || ap_snap.video_active || ap_snap.photo_active {
                                    "PLAYING"
                                } else if this.config.airplay_enabled && ap_snap.running {
                                    "LISTENING"
                                } else {
                                    "OFF"
                                };
                                let ap_badge_c = if ap_snap.audio_active || ap_snap.video_active || ap_snap.photo_active {
                                    Color32::from_rgb(52, 211, 153)
                                } else if this.config.airplay_enabled {
                                    Color32::from_rgb(56, 189, 248)
                                } else {
                                    Color32::from_rgb(148, 163, 184)
                                };
                                egui::Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 11))
                                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24)))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.set_min_width(314.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("AirPlay Receiver")
                                                    .font(FontId::proportional(13.0))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                                egui::Frame::NONE
                                                    .fill(Color32::from_rgba_unmultiplied(ap_badge_c.r(), ap_badge_c.g(), ap_badge_c.b(), 40))
                                                    .corner_radius(CornerRadius::same(6))
                                                    .inner_margin(egui::Margin::symmetric(7, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(ap_badge_txt)
                                                                .font(FontId::proportional(9.5))
                                                                .strong()
                                                                .color(ap_badge_c),
                                                        );
                                                    });
                                            });
                                        });
                                        ui.add_space(3.0);
                                        let ap_detail = if !ap_snap.now_playing_title.is_empty() {
                                            if ap_snap.now_playing_artist.is_empty() {
                                                format!("Now: {}", ap_snap.now_playing_title)
                                            } else {
                                                format!("Now: {} · {}", ap_snap.now_playing_title, ap_snap.now_playing_artist)
                                            }
                                        } else if cast_pb.active {
                                            format!("{}: {}", cast_pb.source, cast_pb.title)
                                        } else if this.config.airplay_enabled {
                                            format!(
                                                "\"{}\" · AirPlay Audio :{} · Web Cast :{}\n{} (iOS Screen Mirroring requires a FairPlay app like AirScreen)",
                                                this.config.airplay_name,
                                                AIRPLAY_AUDIO_PORT,
                                                WEB_COMPANION_PORT,
                                                if ap_snap.last_event.is_empty() {
                                                    "Ready for Apple AirPlay Audio"
                                                } else {
                                                    &ap_snap.last_event
                                                }
                                            )
                                        } else {
                                            "Receiver disabled — press OK on row 1 to enable".to_string()
                                        };
                                        ui.label(
                                            RichText::new(ap_detail)
                                                .font(FontId::proportional(10.5))
                                                .color(Color32::from_rgb(186, 202, 226)),
                                        );
                                    });

                                ui.add_space(8.0);

                                // 2. Google Cast LAN Discovery Card
                                let gc_badge_txt = if cast_pb.active && cast_pb.source == "Manticore Cast" {
                                    "CASTING"
                                } else if cast_env.google_cast_installed {
                                    "READY"
                                } else {
                                    "UNAVAILABLE"
                                };
                                let gc_badge_c = if cast_env.google_cast_installed {
                                    Color32::from_rgb(52, 211, 153)
                                } else {
                                    Color32::from_rgb(248, 113, 113)
                                };
                                egui::Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 11))
                                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24)))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.set_min_width(314.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("Google Cast LAN")
                                                    .font(FontId::proportional(13.0))
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            );
                                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                                egui::Frame::NONE
                                                    .fill(Color32::from_rgba_unmultiplied(gc_badge_c.r(), gc_badge_c.g(), gc_badge_c.b(), 40))
                                                    .corner_radius(CornerRadius::same(6))
                                                    .inner_margin(egui::Margin::symmetric(7, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(gc_badge_txt)
                                                                .font(FontId::proportional(9.5))
                                                                .strong()
                                                                .color(gc_badge_c),
                                                        );
                                                    });
                                            });
                                        });
                                        ui.add_space(3.0);
                                        if cast_env.discovered_cast_devices.is_empty() {
                                            ui.label(
                                                RichText::new(format!(
                                                    "TV Name: {} · Scanning _googlecast._tcp...",
                                                    cast_env.google_cast_friendly_name
                                                ))
                                                .font(FontId::proportional(10.5))
                                                .color(Color32::from_rgb(176, 194, 220)),
                                            );
                                        } else {
                                            for dev in cast_env.discovered_cast_devices.iter().take(3) {
                                                let tag = if dev.is_this_tv { "THIS TV · " } else { "" };
                                                let st = if dev.status.is_empty() { "Ready" } else { &dev.status };
                                                ui.label(
                                                    RichText::new(format!(
                                                        "• {}{} ({}) — {}",
                                                        tag, dev.name, dev.ip, st
                                                    ))
                                                    .font(FontId::proportional(10.2))
                                                    .color(if dev.is_this_tv {
                                                        Color32::from_rgb(125, 211, 252)
                                                    } else {
                                                        Color32::from_rgb(186, 202, 226)
                                                    }),
                                                );
                                            }
                                        }
                                    });

                                ui.add_space(8.0);

                                // 3. Instant Web Cast QR Card
                                egui::Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 11))
                                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24)))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.set_min_width(314.0);
                                        ui.horizontal(|ui| {
                                            egui::Frame::NONE
                                                .fill(Color32::WHITE)
                                                .stroke(Stroke::new(1.5_f32, accent))
                                                .corner_radius(CornerRadius::same(10))
                                                .inner_margin(egui::Margin::same(6))
                                                .show(ui, |ui| {
                                                    let qr_px = 92.0;
                                                    let (qr_rect, _) = ui.allocate_exact_size(Vec2::splat(qr_px), Sense::hover());
                                                    let p = ui.painter();
                                                    if let Ok(code) = qrcode::QrCode::new(cast_url.as_bytes()) {
                                                        let width = code.width();
                                                        let cell = qr_px / width as f32;
                                                        for y in 0..width {
                                                            for x in 0..width {
                                                                if code[(x, y)] == qrcode::Color::Dark {
                                                                    let min = Pos2::new(
                                                                        qr_rect.left() + x as f32 * cell,
                                                                        qr_rect.top() + y as f32 * cell,
                                                                    );
                                                                    p.rect_filled(
                                                                        Rect::from_min_max(
                                                                            min,
                                                                            Pos2::new(min.x + cell + 0.3, min.y + cell + 0.3),
                                                                        ),
                                                                        0.0,
                                                                        Color32::from_rgb(14, 18, 28),
                                                                    );
                                                                }
                                                            }
                                                        }
                                                    }
                                                });
                                            ui.add_space(8.0);
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new("Instant Web Cast")
                                                        .font(FontId::proportional(12.5))
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                );
                                                ui.add_space(3.0);
                                                ui.label(
                                                    RichText::new(
                                                        "Scan from iPhone or Android to push direct HTTPS video URLs or 4K photos straight to this TV.",
                                                    )
                                                    .font(FontId::proportional(10.0))
                                                    .color(Color32::from_rgb(180, 198, 224)),
                                                );
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new(&cast_url)
                                                        .font(FontId::proportional(10.0))
                                                        .strong()
                                                        .color(accent),
                                                );
                                            });
                                        });
                                    });
                            });
                        });
                    },
                );

                if let Some(a) = action {
                    match a {
                        0 => {
                            self.config.airplay_enabled = !self.config.airplay_enabled;
                            if self.config.airplay_enabled {
                                self.airplay.start(
                                    &self.config.airplay_name,
                                    bridge::get_cache_dir(),
                                    ctx.clone(),
                                    self.config.airplay_video_enabled,
                                    self.local_ip.clone(),
                                );
                                self.show_toast(format!(
                                    "AirPlay ON ({})",
                                    self.config.airplay_name
                                ));
                            } else {
                                self.airplay.stop();
                                self.show_toast("AirPlay Receiver OFF");
                            }
                            self.save_config();
                        }
                        1 => {
                            let cur = AIRPLAY_NAME_PRESETS
                                .iter()
                                .position(|&n| n == self.config.airplay_name);
                            let next = match cur {
                                Some(i) => AIRPLAY_NAME_PRESETS[(i + 1) % AIRPLAY_NAME_PRESETS.len()],
                                None => AIRPLAY_NAME_PRESETS[0],
                            };
                            self.config.airplay_name = next.to_string();
                            if self.config.airplay_enabled {
                                self.airplay.start(
                                    &self.config.airplay_name,
                                    bridge::get_cache_dir(),
                                    ctx.clone(),
                                    self.config.airplay_video_enabled,
                                    self.local_ip.clone(),
                                );
                            }
                            self.save_config();
                            self.show_toast(format!("AirPlay Name: {}", self.config.airplay_name));
                        }
                        2 => {
                            let res = bridge::open_google_cast();
                            match res.as_str() {
                                "LAUNCHED" => self.show_toast("Opened Google Cast"),
                                "OPENED_SETTINGS" => self.show_toast("Opened Google Cast settings"),
                                _ => self.show_toast("Google Cast not installed on this device"),
                            }
                        }
                        3 => {
                            if let Some(app) = self.cast_env.third_party_cast_apps.first().cloned() {
                                if !bridge::launch_app(&app.package_name) {
                                    let _ = bridge::open_cast_settings();
                                }
                            } else {
                                let _ = bridge::open_cast_settings();
                            }
                        }
                        4 => {
                            if is_casting_now {
                                bridge::cast_stop();
                                crate::airplay::stop_active_audio_session();
                                self.spawn_refresh_cast_env(ctx.clone());
                                self.show_toast("Stopped active Cast session");
                            } else {
                                bridge::refresh_google_cast_discovery();
                                self.spawn_refresh_cast_env(ctx.clone());
                                self.show_toast("Scanning LAN for Google Cast devices...");
                            }
                        }
                        5 => {
                            self.config.cast_enabled = !self.config.cast_enabled;
                            self.save_config();
                            self.show_toast(if self.config.cast_enabled {
                                "Top-bar Cast icon ON"
                            } else {
                                "Top-bar Cast icon OFF"
                            });
                        }
                        _ => {}
                    }
                }
            }

            ActiveModal::PhoneCompanion => {
                let is_on = self.config.web_companion_enabled && self.web_companion.is_running();
                let url = self.companion_url("");
                let tok = self.web_companion.token();
                let mut action: Option<u8> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowLeft) {
                            self.modal_focus = self.modal_focus.saturating_sub(1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowRight) {
                            self.modal_focus = (self.modal_focus + 1).min(1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            self.modal_close_focused = true;
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            action = Some(self.modal_focus as u8);
                        }
                    });
                }

                self.draw_modal_shell(
                    ctx,
                    "Phone Wi-Fi Companion  ·  Scan with Phone",
                    680.0,
                    400.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 22.0;
                            egui::Frame::NONE
                                .fill(if is_on {
                                    Color32::WHITE
                                } else {
                                    Color32::from_rgb(24, 30, 44)
                                })
                                .stroke(Stroke::new(2.0_f32, accent))
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    let qr_px = 186.0;
                                    let (qr_rect, _) = ui.allocate_exact_size(Vec2::splat(qr_px), Sense::hover());
                                    if is_on {
                                        let p = ui.painter();
                                        if let Ok(code) = qrcode::QrCode::new(url.as_bytes()) {
                                            let width = code.width();
                                            let cell = qr_px / width as f32;
                                            for y in 0..width {
                                                for x in 0..width {
                                                    if code[(x, y)] == qrcode::Color::Dark {
                                                        let min = Pos2::new(
                                                            qr_rect.left() + x as f32 * cell,
                                                            qr_rect.top() + y as f32 * cell,
                                                        );
                                                        p.rect_filled(
                                                            Rect::from_min_max(
                                                                min,
                                                                Pos2::new(min.x + cell + 0.35, min.y + cell + 0.35),
                                                            ),
                                                            0.0,
                                                            Color32::from_rgb(14, 18, 28),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        ui.painter().text(
                                            qr_rect.center(),
                                            Align2::CENTER_CENTER,
                                            "Companion\nOFF",
                                            FontId::proportional(16.0),
                                            Color32::from_rgb(165, 180, 205),
                                        );
                                    }
                                });

                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Control Your TV From Your Phone")
                                        .font(FontId::proportional(17.0))
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(
                                        "Scan the QR code on the same Wi-Fi to:\n• Search & set any Weather City worldwide\n• Upload custom 4K wallpapers from your gallery\n• Clear RAM, switch themes & toggle HUD Overlay\n• Download or restore full JSON settings backups",
                                    )
                                    .font(FontId::proportional(12.5))
                                    .color(Color32::from_rgb(200, 214, 236)),
                                );
                                ui.add_space(10.0);
                                egui::Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 32))
                                    .stroke(Stroke::new(1.0_f32, accent))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(egui::Margin::symmetric(12, 7))
                                    .show(ui, |ui| {
                                        let status_line = if is_on {
                                            url.clone()
                                        } else {
                                            "Server stopped — enable below".to_string()
                                        };
                                        ui.label(
                                            RichText::new(status_line)
                                                .font(FontId::proportional(12.0))
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        if is_on && !tok.is_empty() {
                                            ui.label(
                                                RichText::new(format!("Pairing Token: {tok}"))
                                                    .font(FontId::proportional(11.5))
                                                    .color(Color32::from_rgb(186, 210, 245)),
                                            );
                                        }
                                    });
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let toggle_lbl = if this.config.web_companion_enabled {
                                        "Companion: ON"
                                    } else {
                                        "Companion: OFF"
                                    };
                                    if Self::modal_btn(
                                        ui,
                                        toggle_lbl,
                                        this.config.web_companion_enabled,
                                        this.modal_focus == 0 && !this.modal_close_focused,
                                        accent,
                                    ) {
                                        action = Some(0);
                                    }
                                    ui.add_space(8.0);
                                    if Self::modal_btn(
                                        ui,
                                        "Rotate Token",
                                        false,
                                        this.modal_focus == 1 && !this.modal_close_focused,
                                        accent,
                                    ) {
                                        action = Some(1);
                                    }
                                });
                            });
                        });
                    },
                );

                if let Some(a) = action {
                    if a == 0 {
                        self.config.web_companion_enabled = !self.config.web_companion_enabled;
                        if self.config.web_companion_enabled {
                            self.local_ip = bridge::get_local_ip();
                            self.web_companion.start(
                                self.web_tx.clone(),
                                ctx.clone(),
                                bridge::get_cache_dir(),
                                self.config_snapshot.clone(),
                                &self.local_ip,
                            );
                            self.show_toast("Phone Companion Server ON");
                        } else {
                            self.web_companion.stop();
                            self.show_toast("Phone Companion Server OFF");
                        }
                        self.save_config();
                    } else {
                        let _ = self.web_companion.rotate_token();
                        self.show_toast("Rotated pairing token — rescan QR code");
                    }
                }
            }

            ActiveModal::Backup => {
                let mut action: Option<u8> = None;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowLeft) {
                            self.modal_focus = self.modal_focus.saturating_sub(1);
                        } else if i.key_pressed(Key::ArrowRight) {
                            self.modal_focus = (self.modal_focus + 1).min(1);
                        } else if i.key_pressed(Key::ArrowUp) {
                            self.modal_close_focused = true;
                        } else if i.key_pressed(Key::Enter) || i.key_pressed(Key::Space) {
                            action = Some(self.modal_focus as u8);
                        }
                    });
                }

                self.draw_modal_shell(
                    ctx,
                    "Backup & Restore  ·  Launcher Configuration JSON",
                    560.0,
                    250.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.label(
                            RichText::new(
                                "Save or restore all pinned favorites, custom app names, folders, themes, weather city, and HUD overlay settings.",
                            )
                            .font(FontId::proportional(13.0))
                            .color(Color32::from_rgb(200, 214, 236)),
                        );
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("Tip: You can also download/upload JSON backups from your phone via Phone Companion.")
                                .font(FontId::proportional(11.5))
                                .color(Color32::from_rgb(165, 184, 212)),
                        );
                        ui.add_space(18.0);
                        ui.horizontal(|ui| {
                            if Self::modal_btn(ui, "Export Backup", true, this.modal_focus == 0, accent) {
                                action = Some(0);
                            }
                            ui.add_space(8.0);
                            if Self::modal_btn(ui, "Restore Backup", false, this.modal_focus == 1, accent) {
                                action = Some(1);
                            }
                        });
                    },
                );

                if let Some(a) = action {
                    if a == 0 {
                        if let Ok(json) = serde_json::to_string_pretty(&self.config.sanitized_for_export()) {
                            let res = bridge::export_backup(&json);
                            if res.starts_with("ERR:") {
                                self.show_toast(format!("Backup error: {res}"));
                            } else {
                                self.show_toast("✓ Exported astryx_launcher_backup.json");
                            }
                        }
                    } else {
                        let raw = bridge::import_backup();
                        if raw.is_empty() {
                            self.show_toast("No backup file found yet");
                        } else if let Ok(cfg) = serde_json::from_str::<LauncherConfig>(&raw) {
                            self.apply_restored_config(cfg, ctx);
                            self.show_toast("✓ Restored launcher backup!");
                            self.close_modal_step();
                        } else {
                            self.show_toast("Backup file is invalid JSON");
                        }
                    }
                }
            }

            ActiveModal::StartupOptions => {
                const ROW_COUNT: usize = 4;
                let mut trigger = false;
                if allow_keys {
                    ctx.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            self.modal_focus = (self.modal_focus + 1).min(ROW_COUNT - 1);
                            self.modal_focus_changed = true;
                        } else if i.key_pressed(Key::ArrowUp) {
                            if self.modal_focus == 0 {
                                self.modal_close_focused = true;
                            } else {
                                self.modal_focus -= 1;
                                self.modal_focus_changed = true;
                            }
                        } else if i.key_pressed(Key::Enter)
                            || i.key_pressed(Key::Space)
                            || i.key_pressed(Key::ArrowLeft)
                            || i.key_pressed(Key::ArrowRight)
                        {
                            trigger = true;
                        }
                    });
                }

                let app_name = if self.config.startup_app_pkg.is_empty() {
                    "None selected".to_string()
                } else {
                    self.apps
                        .iter()
                        .find(|a| a.package_name == self.config.startup_app_pkg)
                        .map(|a| self.display_label(a))
                        .unwrap_or_else(|| self.config.startup_app_pkg.clone())
                };

                let mut apply_idx: Option<usize> = if trigger { Some(self.modal_focus) } else { None };

                self.draw_modal_shell(
                    ctx,
                    "Startup Options  ·  Action when TV turns on",
                    640.0,
                    365.0,
                    |this, ui, _ctx| {
                        let accent = this.config.accent();
                        ui.label(
                            RichText::new(
                                "Choose what Manticore opens automatically when your TV boots up. Press BACK during the startup countdown to stay on Home.",
                            )
                            .font(FontId::proportional(12.0))
                            .color(Color32::from_rgb(185, 202, 226)),
                        );
                        ui.add_space(10.0);

                        let rows: [(&str, &str, String, usize); ROW_COUNT] = [
                            (
                                "On TV Turn-On",
                                "Stay on Home, launch a chosen app, resume last app, or open TV/HDMI input",
                                this.config.startup_mode.label().to_string(),
                                100,
                            ),
                            (
                                "Chosen Startup App",
                                "Press OK to cycle through installed apps",
                                app_name.clone(),
                                201,
                            ),
                            (
                                "Startup Delay",
                                "Grace period before auto-launching (press BACK to cancel)",
                                if this.config.startup_delay_secs == 0 {
                                    "Instant".to_string()
                                } else {
                                    format!("{}s", this.config.startup_delay_secs)
                                },
                                3,
                            ),
                            (
                                "Test Startup Action Now",
                                "Run your configured startup action immediately",
                                "Run ›".to_string(),
                                14,
                            ),
                        ];

                        for (idx, (title, sub, val, ic)) in rows.iter().enumerate() {
                            let focused = this.modal_focus == idx;
                            let resp = egui::Frame::NONE
                                .fill(if focused {
                                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 48)
                                } else {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 10)
                                })
                                .stroke(if focused {
                                    Stroke::new(1.8_f32, accent)
                                } else {
                                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 18))
                                })
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(egui::Margin::symmetric(14, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                                        let sc = Self::setting_icon_color(*ic);
                                        ui.painter().circle_filled(
                                            ir.center(),
                                            12.5,
                                            if focused {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 32)
                                            } else {
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                                            },
                                        );
                                        Self::draw_setting_icon(ui.painter(), ir.center(), *ic, sc);
                                        ui.add_space(6.0);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(*title).font(FontId::proportional(13.5)).strong().color(Color32::WHITE));
                                            ui.label(RichText::new(*sub).font(FontId::proportional(10.5)).color(Color32::from_rgb(172, 188, 214)));
                                        });
                                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                            egui::Frame::NONE
                                                .fill(Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), if focused { 95 } else { 38 }))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(egui::Margin::symmetric(10, 4))
                                                .show(ui, |ui| {
                                                    ui.label(RichText::new(val).font(FontId::proportional(11.5)).strong().color(Color32::WHITE));
                                                });
                                        });
                                    });
                                })
                                .response;
                            if focused && this.modal_focus_changed {
                                resp.scroll_to_me(Some(Align::Center));
                                this.modal_focus_changed = false;
                            }
                            if resp.clicked() {
                                this.modal_focus = idx;
                                apply_idx = Some(idx);
                            }
                            ui.add_space(6.0);
                        }
                    },
                );

                if let Some(idx) = apply_idx {
                    match idx {
                        0 => {
                            self.config.startup_mode = self.config.startup_mode.next();
                            self.save_config();
                        }
                        1 => {
                            if !visible.is_empty() {
                                let cur = visible
                                    .iter()
                                    .position(|a| a.package_name == self.config.startup_app_pkg);
                                let next_pkg = match cur {
                                    None => visible[0].package_name.clone(),
                                    Some(i) if i + 1 < visible.len() => {
                                        visible[i + 1].package_name.clone()
                                    }
                                    _ => String::new(),
                                };
                                self.config.startup_app_pkg = next_pkg;
                                self.save_config();
                            }
                        }
                        2 => {
                            self.config.startup_delay_secs = match self.config.startup_delay_secs {
                                0 => 2,
                                2 => 5,
                                _ => 0,
                            };
                            self.save_config();
                        }
                        3 => match self.config.startup_mode {
                            StartupMode::Home => self.show_toast("Startup action is set to Stay on Home"),
                            StartupMode::LaunchApp => {
                                let pkg = self.config.startup_app_pkg.clone();
                                if pkg.is_empty() {
                                    self.show_toast("Pick a Chosen Startup App first");
                                } else {
                                    self.modal = ActiveModal::None;
                                    self.modal_stack.clear();
                                    self.launch_app(&pkg);
                                }
                            }
                            StartupMode::LastUsedApp => {
                                if let Some(pkg) = self.config.recents.first().cloned() {
                                    self.modal = ActiveModal::None;
                                    self.modal_stack.clear();
                                    self.launch_app(&pkg);
                                } else {
                                    self.show_toast("No recently used app yet");
                                }
                            }
                            StartupMode::HdmiInput => {
                                bridge::open_tv_inputs();
                            }
                        },
                        _ => {}
                    }
                }
            }
        }
    }
    fn draw_zenith_home(&mut self, ctx: &egui::Context, visible: &[TvAppInfo]) {
        let accent = self.config.accent();
        let screen = ctx.screen_rect();

        // 1. Top-Left Date, Time & Weather Pill + Top-Right Quick Icons Capsule
        if self.config.show_header {
            self.draw_top_left_clock_pill(ctx, 18.0);
            self.draw_top_right_dock_pill(
                ctx,
                "zenith_top_bar",
                "zenith_top_bar",
                18.0,
                32.0,
                36.0,
                14.5,
                4.5,
                26,
                12.0,
                8.0,
            );
        }

        // 2. Vertically Centered Floating Circular App Icons (no spotlight title & no outer pill box)
        let focused_idx = match self.focus {
            FocusTarget::App(i) if i < visible.len() => Some(i),
            _ => None,
        };
        let icon_d = (self.config.icon_size.px() * 0.94).clamp(60.0, 82.0);
        let slot_w = icon_d + 30.0;
        let slot_h = if self.config.show_labels {
            icon_d + 44.0
        } else {
            icon_d + 24.0
        };
        let gap = 8.0_f32;
        let strip_max_w = (screen.width() - 56.0).max(320.0);
        let mut to_launch: Option<String> = None;
        let mut to_context: Option<String> = None;

        egui::Area::new(egui::Id::new("zenith_bottom_dock"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.set_max_width(strip_max_w);
                if visible.is_empty() {
                    ui.label(
                        RichText::new("Loading installed Android TV apps...")
                            .font(FontId::proportional(15.0))
                            .color(Color32::from_rgb(200, 214, 235)),
                    );
                } else {
                    ScrollArea::horizontal()
                        .id_salt("zenith_dock_scroll")
                        .auto_shrink([true, true])
                        .show(ui, |ui| {
                            let pad_x = 16.0_f32;
                            let total_w = (visible.len() as f32 * slot_w
                                + visible.len().saturating_sub(1) as f32 * gap
                                + pad_x * 2.0)
                                .max(slot_w + pad_x * 2.0);
                            let (strip_rect, _) =
                                ui.allocate_exact_size(Vec2::new(total_w, slot_h), Sense::hover());

                            // Draw each floating circular app icon with liquid-glass circular border
                            for (idx, app) in visible.iter().enumerate() {
                                self.request_icon(&app.package_name, ctx);
                                let x0 = strip_rect.left() + pad_x + idx as f32 * (slot_w + gap);
                                let slot_rect = Rect::from_min_size(
                                    Pos2::new(x0, strip_rect.top()),
                                    Vec2::new(slot_w, slot_h),
                                );
                                let resp = ui.interact(
                                    slot_rect,
                                    egui::Id::new(("zenith_slot", idx)),
                                    Sense::click(),
                                );
                                let is_focused = self.modal == ActiveModal::None
                                    && self.focus == FocusTarget::App(idx);
                                if is_focused && self.focus_changed {
                                    ui.scroll_to_rect(slot_rect.expand(44.0), Some(Align::Center));
                                    self.focus_changed = false;
                                }

                                let t = ctx.animate_bool_with_time(
                                    egui::Id::new(("zenith_tile_lift", idx)),
                                    is_focused,
                                    0.065,
                                );
                                // Elastic Magnetic Wave: gently lift & scale immediate neighbors
                                let is_neighbor = self.config.focus_anim == FocusAnimStyle::MagneticWave
                                    && focused_idx
                                        .map(|fi| fi.abs_diff(idx) == 1)
                                        .unwrap_or(false);
                                let nt = ctx.animate_bool_with_time(
                                    egui::Id::new(("zenith_wave_n", idx)),
                                    is_neighbor,
                                    0.08,
                                );
                                let (float_y, breath) = self.resting_focus_motion(is_focused, t);
                                let base_center = Pos2::new(
                                    slot_rect.center().x,
                                    slot_rect.top() + icon_d * 0.5 + 12.0 - t * 4.5 - nt * 2.0,
                                );
                                let center = Pos2::new(base_center.x, base_center.y - float_y);
                                let radius = icon_d * (0.45 + t * 0.072 + nt * 0.03 + breath * 0.008);
                                let p = ui.painter();

                                // Grounded soft drop shadow so floating icons pop cleanly off any wallpaper
                                p.circle_filled(
                                    base_center + Vec2::new(0.0, 5.0 + t * 2.5),
                                    radius + 3.0 + breath * 1.6,
                                    Color32::from_rgba_unmultiplied(
                                        0,
                                        0,
                                        0,
                                        (105.0 + t * 42.0 - breath * 14.0) as u8,
                                    ),
                                );

                                // Soft frosted-glass outer bezel cushion around every circular icon
                                p.circle_filled(
                                    center,
                                    radius + 3.6,
                                    Color32::from_rgba_unmultiplied(
                                        255,
                                        255,
                                        255,
                                        if is_focused { 41 } else { 30 },
                                    ),
                                );

                                // Vibrant focus glow + breathing aura
                                if t > 0.01 {
                                    if breath > 0.01 {
                                        p.circle_filled(
                                            center,
                                            radius + 11.0 + breath * 3.8,
                                            Color32::from_rgba_unmultiplied(
                                                accent.r(),
                                                accent.g(),
                                                accent.b(),
                                                (breath * 40.0) as u8,
                                            ),
                                        );
                                    }
                                    p.circle_filled(
                                        center,
                                        radius + 7.0 * t + breath * 1.6,
                                        Color32::from_rgba_unmultiplied(
                                            accent.r(),
                                            accent.g(),
                                            accent.b(),
                                            (t * 78.0 + breath * 22.0) as u8,
                                        ),
                                    );
                                }
                                self.draw_focus_effects(ctx, p, center, radius + 3.0, is_focused, accent);

                                if let Some(tex) = self.icon_textures.get(&app.package_name) {
                                    p.image(
                                        tex.id(),
                                        Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    p.circle_filled(center, radius, Color32::from_rgb(36, 46, 68));
                                    let initial = app
                                        .label
                                        .chars()
                                        .next()
                                        .unwrap_or('A')
                                        .to_uppercase()
                                        .to_string();
                                    p.text(
                                        center,
                                        Align2::CENTER_CENTER,
                                        initial,
                                        FontId::proportional(radius * 0.72),
                                        Color32::WHITE,
                                    );
                                }

                                // Crisp translucent liquid-glass circular border + specular catchlight
                                Self::draw_circular_glass_rim(p, center, radius, is_focused, accent);
                                self.draw_resting_focus_overlay(
                                    ctx,
                                    p,
                                    center,
                                    radius + 3.2,
                                    is_focused,
                                    t,
                                    accent,
                                );

                                // Golden star dot badge on top-right of pinned favorite icons
                                if self.config.favorites.contains(&app.package_name) {
                                    let glass_r = radius + 3.2;
                                    let badge_c = center + Vec2::new(glass_r * 0.68, -glass_r * 0.68);
                                    p.circle_filled(badge_c, 6.2, Color32::from_rgb(16, 20, 32));
                                    p.circle_filled(badge_c, 4.4, Color32::from_rgb(250, 204, 21));
                                }

                                if self.config.show_labels {
                                    let mut lbl = self.display_label(app);
                                    if lbl.chars().count() > 12 {
                                        lbl = format!("{}…", lbl.chars().take(11).collect::<String>());
                                    }
                                    let lbl_pos = Pos2::new(slot_rect.center().x, center.y + radius + 16.0);
                                    let lbl_font = FontId::proportional(if is_focused { 12.0 } else { 11.0 });
                                    p.text(
                                        lbl_pos + Vec2::new(0.0, 1.4),
                                        Align2::CENTER_CENTER,
                                        &lbl,
                                        lbl_font.clone(),
                                        Color32::from_rgba_unmultiplied(0, 0, 0, 190),
                                    );
                                    p.text(
                                        lbl_pos,
                                        Align2::CENTER_CENTER,
                                        lbl,
                                        lbl_font,
                                        if is_focused {
                                            Color32::WHITE
                                        } else {
                                            Color32::from_rgba_unmultiplied(236, 242, 252, 235)
                                        },
                                    );
                                }

                                if resp.clicked() {
                                    self.focus = FocusTarget::App(idx);
                                    to_launch = Some(app.package_name.clone());
                                } else if resp.secondary_clicked() {
                                    self.focus = FocusTarget::App(idx);
                                    to_context = Some(app.package_name.clone());
                                }
                            }
                        });
                }
            });

        if let Some(pkg) = to_launch {
            self.launch_app(&pkg);
        }
        if let Some(pkg) = to_context {
            self.open_modal(ActiveModal::AppContext(pkg));
        }
    }

    fn draw_ss_arc(
        p: &egui::Painter,
        center: Pos2,
        r: f32,
        start_deg: f32,
        sweep_deg: f32,
        stroke: Stroke,
        steps: usize,
    ) {
        let steps = steps.max(4);
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let deg = start_deg + sweep_deg * (i as f32 / steps as f32);
            let rad = deg.to_radians();
            pts.push(Pos2::new(center.x + rad.cos() * r, center.y + rad.sin() * r));
        }
        p.add(egui::Shape::line(pts, stroke));
    }

    fn draw_ss_weather_icon(p: &egui::Painter, center: Pos2, r: f32, accent: Color32) {
        p.circle_filled(
            center + Vec2::new(r * 0.26, -r * 0.22),
            r * 0.50,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 68),
        );
        p.circle_filled(
            center + Vec2::new(r * 0.26, -r * 0.22),
            r * 0.30,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 218),
        );
        let cloud = Color32::from_rgba_unmultiplied(236, 244, 255, 235);
        p.circle_filled(center + Vec2::new(-r * 0.22, r * 0.14), r * 0.34, cloud);
        p.circle_filled(center + Vec2::new(r * 0.04, r * 0.02), r * 0.42, cloud);
        p.circle_filled(center + Vec2::new(r * 0.36, r * 0.18), r * 0.28, cloud);
        p.rect_filled(
            Rect::from_min_size(
                center + Vec2::new(-r * 0.54, r * 0.08),
                Vec2::new(r * 1.12, r * 0.40),
            ),
            CornerRadius::same((r * 0.20).max(2.0) as u8),
            cloud,
        );
    }

    fn draw_ss_horizon_arc(
        p: &egui::Painter,
        rect: Rect,
        day_frac: f32,
        accent: Color32,
        accent2: Color32,
    ) {
        let base_y = rect.top() + rect.height() * 0.80;
        let arc_h = rect.height() * 0.64;
        let x0 = rect.left() + 6.0;
        let x1 = rect.right() - 6.0;
        p.line_segment(
            [Pos2::new(x0, base_y), Pos2::new(x1, base_y)],
            Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 40)),
        );
        let steps = 40usize;
        let lit_steps = ((day_frac * steps as f32).round() as usize).clamp(1, steps);
        let mut full_pts = Vec::with_capacity(steps + 1);
        let mut lit_pts = Vec::with_capacity(lit_steps + 1);
        let mut dot_pos = Pos2::new(x0, base_y);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let pt = Pos2::new(x0 + t * (x1 - x0), base_y - (t * std::f32::consts::PI).sin() * arc_h);
            full_pts.push(pt);
            if i <= lit_steps {
                lit_pts.push(pt);
                dot_pos = pt;
            }
        }
        p.add(egui::Shape::line(
            full_pts,
            Stroke::new(2.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
        ));
        let blend = Color32::from_rgb(
            ((accent.r() as u16 + accent2.r() as u16) / 2) as u8,
            ((accent.g() as u16 + accent2.g() as u16) / 2) as u8,
            ((accent.b() as u16 + accent2.b() as u16) / 2) as u8,
        );
        p.add(egui::Shape::line(lit_pts, Stroke::new(3.2_f32, blend)));
        p.circle_filled(
            dot_pos,
            9.5,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 88),
        );
        p.circle_filled(dot_pos, 4.2, Color32::WHITE);
    }

    fn draw_ambient_screensaver(&self, ctx: &egui::Context) {
        let time_str = self.cached_time_str.clone();
        let accent = self.config.accent();
        let accent2 = self.config.accent2();
        let temp_str = self
            .weather
            .as_ref()
            .map(|w| self.fmt_temp(w.temp_c))
            .unwrap_or_else(|| "--°".to_string());
        let cond_str = self
            .weather
            .as_ref()
            .map(|w| w.condition)
            .unwrap_or("Clear");
        let temp_val = self.weather.as_ref().map(|w| w.temp_c).unwrap_or(12);

        // Subtle OLED burn-in protection: orbital minute-based pixel shift
        let now = Local::now();
        let hour = now.hour();
        let min = now.minute();
        let sec = now.second();
        let mins = (hour * 60 + min) as f32;
        let total_secs = (hour * 3600 + min * 60 + sec) as f32;
        let day_frac = (total_secs / 86400.0).clamp(0.0, 1.0);
        let day_pct = (day_frac * 100.0).round() as u32;
        let oled_shift = Vec2::new((mins * 0.41).sin() * 44.0, (mins * 0.27).cos() * 26.0);
        let disp_hour = if self.config.clock_24h {
            hour
        } else {
            let h12 = hour % 12;
            if h12 == 0 { 12 } else { h12 }
        };
        let hh = format!("{:02}", disp_hour);
        let mm = format!("{:02}", min);
        let ss = format!("{:02}", sec);
        let date_short_upper = self.cached_date_short.to_uppercase();
        let city_upper = self.config.weather_city.to_uppercase();

        egui::Area::new(egui::Id::new("ambient_screensaver"))
            .anchor(Align2::CENTER_CENTER, oled_shift)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| match self.config.screensaver_style {
                ScreensaverStyle::Astrolabe => {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(410.0), Sense::hover());
                    let p = ui.painter();
                    let c = rect.center();
                    let outer_r = 196.0_f32;

                    // Translucent frosted liquid-glass watch dial
                    p.circle_filled(c, outer_r, Color32::from_rgba_unmultiplied(11, 16, 30, 222));
                    p.circle_stroke(
                        c,
                        outer_r,
                        Stroke::new(2.2, Color32::from_rgba_unmultiplied(255, 255, 255, 46)),
                    );
                    Self::draw_ss_arc(
                        p,
                        c,
                        outer_r,
                        200.0,
                        78.0,
                        Stroke::new(2.4, Color32::from_rgba_unmultiplied(255, 255, 255, 168)),
                        20,
                    );
                    Self::draw_ss_arc(
                        p,
                        c,
                        outer_r,
                        22.0,
                        62.0,
                        Stroke::new(1.6, Color32::from_rgba_unmultiplied(accent2.r(), accent2.g(), accent2.b(), 110)),
                        16,
                    );

                    // 24h solar progress rim
                    let arc_r = outer_r - 8.0;
                    p.circle_stroke(
                        c,
                        arc_r,
                        Stroke::new(3.0, Color32::from_rgba_unmultiplied(255, 255, 255, 24)),
                    );
                    Self::draw_ss_arc(
                        p,
                        c,
                        arc_r,
                        -90.0,
                        (day_frac * 360.0).max(4.0),
                        Stroke::new(3.2, accent),
                        48,
                    );

                    // 60 precision bezel ticks
                    let tick_outer = outer_r - 15.0;
                    for i in 0..60 {
                        let a = (i as f32 * 6.0 - 90.0).to_radians();
                        let is_cardinal = i % 15 == 0;
                        let is_hour = i % 5 == 0;
                        let len = if is_cardinal { 14.0 } else if is_hour { 9.5 } else { 4.5 };
                        let sw = if is_cardinal { 2.8 } else if is_hour { 1.8 } else { 1.0 };
                        let col = if is_cardinal {
                            accent
                        } else if is_hour {
                            Color32::from_rgba_unmultiplied(235, 245, 255, 210)
                        } else {
                            Color32::from_rgba_unmultiplied(185, 204, 232, 85)
                        };
                        p.line_segment(
                            [
                                Pos2::new(c.x + a.cos() * (tick_outer - len), c.y + a.sin() * (tick_outer - len)),
                                Pos2::new(c.x + a.cos() * tick_outer, c.y + a.sin() * tick_outer),
                            ],
                            Stroke::new(sw, col),
                        );
                    }

                    // Concentric astrolabe rings
                    p.circle_stroke(c, outer_r * 0.64, Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 28)));
                    p.circle_stroke(c, outer_r * 0.34, Stroke::new(1.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 60)));

                    // Left (Weather) & Right (Date) sub-dials
                    let sub_r = outer_r * 0.255;
                    let sub_x = outer_r * 0.44;
                    let left_sub = Pos2::new(c.x - sub_x, c.y + 4.0);
                    let right_sub = Pos2::new(c.x + sub_x, c.y + 4.0);
                    for sc in [left_sub, right_sub] {
                        p.circle_filled(sc, sub_r, Color32::from_rgba_unmultiplied(14, 20, 36, 185));
                        p.circle_stroke(sc, sub_r, Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 255, 255, 50)));
                        Self::draw_ss_arc(
                            p,
                            sc,
                            sub_r,
                            205.0,
                            70.0,
                            Stroke::new(1.4, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 140)),
                            12,
                        );
                    }
                    Self::draw_ss_weather_icon(p, left_sub + Vec2::new(0.0, -sub_r * 0.38), sub_r * 0.28, accent);
                    p.text(left_sub + Vec2::new(0.0, 4.0), Align2::CENTER_CENTER, &temp_str, FontId::proportional(15.0), Color32::WHITE);
                    p.text(left_sub + Vec2::new(0.0, 20.0), Align2::CENTER_CENTER, &cond_str, FontId::proportional(9.5), Color32::from_rgba_unmultiplied(195, 212, 238, 205));

                    // Crescent moon inside right sub-dial
                    let moon_c = right_sub + Vec2::new(0.0, -sub_r * 0.36);
                    p.circle_filled(moon_c, sub_r * 0.20, Color32::from_rgba_unmultiplied(226, 238, 255, 235));
                    p.circle_filled(moon_c + Vec2::new(sub_r * 0.08, -sub_r * 0.03), sub_r * 0.17, Color32::from_rgba_unmultiplied(14, 20, 36, 255));
                    p.text(right_sub + Vec2::new(0.0, 4.0), Align2::CENTER_CENTER, &date_short_upper, FontId::proportional(11.0), Color32::WHITE);
                    p.text(right_sub + Vec2::new(0.0, 19.0), Align2::CENTER_CENTER, &city_upper, FontId::proportional(8.5), accent);

                    // Bottom digital capsule readout
                    let cap = Rect::from_center_size(c + Vec2::new(0.0, outer_r * 0.56), Vec2::new(118.0, 28.0));
                    p.rect_filled(cap, CornerRadius::same(14), Color32::from_rgba_unmultiplied(8, 12, 24, 215));
                    p.rect_stroke(cap, CornerRadius::same(14), Stroke::new(1.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 120)), egui::StrokeKind::Inside);
                    p.text(cap.center(), Align2::CENTER_CENTER, &time_str, FontId::proportional(15.5), Color32::from_rgb(240, 248, 255));

                    // Precision hands (Hour, Minute, Second)
                    let h_ang = (((hour % 12) as f32 + min as f32 / 60.0) * 30.0 - 90.0).to_radians();
                    let m_ang = ((min as f32 + sec as f32 / 60.0) * 6.0 - 90.0).to_radians();
                    let s_ang = (sec as f32 * 6.0 - 90.0).to_radians();
                    p.line_segment(
                        [
                            Pos2::new(c.x - h_ang.cos() * 12.0, c.y - h_ang.sin() * 12.0),
                            Pos2::new(c.x + h_ang.cos() * outer_r * 0.48, c.y + h_ang.sin() * outer_r * 0.48),
                        ],
                        Stroke::new(5.0, Color32::from_rgba_unmultiplied(245, 250, 255, 240)),
                    );
                    p.line_segment(
                        [
                            Pos2::new(c.x - m_ang.cos() * 14.0, c.y - m_ang.sin() * 14.0),
                            Pos2::new(c.x + m_ang.cos() * outer_r * 0.72, c.y + m_ang.sin() * outer_r * 0.72),
                        ],
                        Stroke::new(3.2, Color32::WHITE),
                    );
                    let s_tip = Pos2::new(c.x + s_ang.cos() * outer_r * 0.80, c.y + s_ang.sin() * outer_r * 0.80);
                    p.line_segment([c, s_tip], Stroke::new(4.6, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 82)));
                    p.line_segment(
                        [Pos2::new(c.x - s_ang.cos() * 20.0, c.y - s_ang.sin() * 20.0), s_tip],
                        Stroke::new(1.8, accent),
                    );
                    p.circle_filled(s_tip, 3.2, accent);
                    p.circle_filled(c, 6.5, accent);
                    p.circle_filled(c, 3.0, Color32::from_rgb(10, 14, 26));
                }

                ScreensaverStyle::FlipClock => {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(560.0, 286.0), Sense::hover());
                    let p = ui.painter();
                    let top_y = rect.top() + 8.0;
                    let draw_flip_card = |r: Rect, txt: &str, font_sz: f32| {
                        p.rect_filled(r, CornerRadius::same(22), Color32::from_rgba_unmultiplied(20, 27, 45, 228));
                        let bot = Rect::from_min_max(Pos2::new(r.left(), r.center().y), r.max);
                        p.rect_filled(bot, CornerRadius::same(22), Color32::from_rgba_unmultiplied(8, 12, 22, 120));
                        p.rect_stroke(r, CornerRadius::same(22), Stroke::new(1.4, Color32::from_rgba_unmultiplied(255, 255, 255, 86)), egui::StrokeKind::Inside);
                        p.text(r.center(), Align2::CENTER_CENTER, txt, FontId::proportional(font_sz), Color32::from_rgb(246, 250, 255));
                        // Center hinge seam + metallic pins
                        p.line_segment([Pos2::new(r.left(), r.center().y), Pos2::new(r.right(), r.center().y)], Stroke::new(2.6, Color32::from_rgba_unmultiplied(0, 0, 0, 195)));
                        p.line_segment([Pos2::new(r.left(), r.center().y + 1.6), Pos2::new(r.right(), r.center().y + 1.6)], Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42)));
                        p.rect_filled(Rect::from_min_size(Pos2::new(r.left() + 3.0, r.center().y - 7.0), Vec2::new(5.5, 14.0)), CornerRadius::same(2), Color32::from_rgba_unmultiplied(195, 212, 236, 155));
                        p.rect_filled(Rect::from_min_size(Pos2::new(r.right() - 8.5, r.center().y - 7.0), Vec2::new(5.5, 14.0)), CornerRadius::same(2), Color32::from_rgba_unmultiplied(195, 212, 236, 155));
                    };

                    let h_rect = Rect::from_min_size(Pos2::new(rect.left() + 14.0, top_y), Vec2::new(178.0, 194.0));
                    let m_rect = Rect::from_min_size(Pos2::new(h_rect.right() + 42.0, top_y), Vec2::new(178.0, 194.0));
                    let s_rect = Rect::from_min_size(Pos2::new(m_rect.right() + 18.0, top_y + 86.0), Vec2::new(94.0, 108.0));

                    draw_flip_card(h_rect, &hh, 112.0);
                    let dot_a: u8 = if sec % 2 == 0 { 242 } else { 108 };
                    let dot_col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), dot_a);
                    let colon_x = (h_rect.right() + m_rect.left()) * 0.5;
                    p.circle_filled(Pos2::new(colon_x, h_rect.center().y - 18.0), 6.5, dot_col);
                    p.circle_filled(Pos2::new(colon_x, h_rect.center().y + 18.0), 6.5, dot_col);
                    draw_flip_card(m_rect, &mm, 112.0);
                    if !self.config.clock_24h {
                        p.text(
                            Pos2::new(s_rect.center().x, s_rect.top() - 16.0),
                            Align2::CENTER_CENTER,
                            if hour >= 12 { "PM" } else { "AM" },
                            FontId::proportional(13.0),
                            accent,
                        );
                    }
                    draw_flip_card(s_rect, &ss, 52.0);

                    // Bottom frosted weather/date ribbon + day progress line
                    let rib = Rect::from_center_size(Pos2::new(rect.center().x, rect.bottom() - 28.0), Vec2::new(470.0, 48.0));
                    p.rect_filled(rib, CornerRadius::same(22), Color32::from_rgba_unmultiplied(10, 15, 28, 202));
                    p.rect_stroke(rib, CornerRadius::same(22), Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 255, 255, 48)), egui::StrokeKind::Inside);
                    let rib_txt = format!("{}  •  {}  •  {} {}", date_short_upper, city_upper, temp_str, cond_str.to_uppercase());
                    p.text(rib.center() + Vec2::new(0.0, -6.0), Align2::CENTER_CENTER, rib_txt, FontId::proportional(13.5), Color32::from_rgb(232, 242, 255));
                    let bar_bg = Rect::from_center_size(rib.center() + Vec2::new(0.0, 12.0), Vec2::new(340.0, 3.0));
                    p.rect_filled(bar_bg, CornerRadius::same(2), Color32::from_rgba_unmultiplied(255, 255, 255, 30));
                    let bar_fg = Rect::from_min_size(bar_bg.min, Vec2::new((bar_bg.width() * day_frac).max(6.0), 3.0));
                    p.rect_filled(bar_fg, CornerRadius::same(2), accent);
                }

                ScreensaverStyle::Orrery => {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(560.0, 440.0), Sense::hover());
                    let p = ui.painter();
                    let c = rect.center();

                    let orbits: [(f32, f32, f32, f32, f32, Color32); 4] = [
                        (132.0, 108.0, -14.0_f32.to_radians(), (sec as f32 / 60.0) * std::f32::consts::TAU, 5.5, accent),
                        (174.0, 134.0, 18.0_f32.to_radians(), ((min as f32 + sec as f32 / 60.0) / 60.0) * std::f32::consts::TAU + 1.1, 7.0, Color32::from_rgb(190, 224, 255)),
                        (218.0, 162.0, -9.0_f32.to_radians(), (total_secs / 43200.0) * std::f32::consts::TAU + 2.6, 8.2, accent2),
                        (258.0, 186.0, 6.0_f32.to_radians(), (total_secs / 86400.0) * std::f32::consts::TAU + 4.4, 6.4, Color32::from_rgb(125, 211, 252)),
                    ];
                    for (rx, ry, tilt, ang, pr, col) in orbits {
                        let ct = tilt.cos();
                        let st = tilt.sin();
                        let rot = |x: f32, y: f32| Pos2::new(c.x + x * ct - y * st, c.y + x * st + y * ct);
                        let mut pts = Vec::with_capacity(65);
                        for i in 0..=64 {
                            let a = (i as f32) * std::f32::consts::TAU / 64.0;
                            pts.push(rot(a.cos() * rx, a.sin() * ry));
                        }
                        p.add(egui::Shape::line(pts, Stroke::new(1.25, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 72))));
                        for t in 1..=8 {
                            let ta = ang - t as f32 * 0.085;
                            let tp = rot(ta.cos() * rx, ta.sin() * ry);
                            let alpha = ((0.45 * (1.0 - t as f32 / 9.0)).max(0.04) * 255.0) as u8;
                            p.circle_filled(tp, pr * (1.0 - t as f32 * 0.09), Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), alpha));
                        }
                        let pp = rot(ang.cos() * rx, ang.sin() * ry);
                        p.circle_filled(pp, pr * 2.4, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 76));
                        p.circle_filled(pp, pr, col);
                        p.circle_filled(pp + Vec2::new(-pr * 0.22, -pr * 0.22), pr * 0.42, Color32::from_rgba_unmultiplied(255, 255, 255, 224));
                    }

                    // Central liquid-glass time core
                    let core_r = 96.0_f32;
                    p.circle_filled(c, core_r, Color32::from_rgba_unmultiplied(13, 19, 36, 232));
                    p.circle_stroke(c, core_r, Stroke::new(1.8, Color32::from_rgba_unmultiplied(255, 255, 255, 58)));
                    Self::draw_ss_arc(p, c, core_r, 205.0, 72.0, Stroke::new(2.2, Color32::from_rgba_unmultiplied(255, 255, 255, 175)), 18);
                    Self::draw_ss_arc(p, c, core_r - 7.0, -90.0, ((sec as f32 / 60.0) * 360.0).max(3.0), Stroke::new(2.6, accent), 36);
                    p.text(c + Vec2::new(0.0, -8.0), Align2::CENTER_CENTER, format!("{hh}:{mm}"), FontId::proportional(46.0), Color32::WHITE);
                    p.text(c + Vec2::new(0.0, 26.0), Align2::CENTER_CENTER, &ss, FontId::proportional(14.5), accent);

                    // Top & Bottom telemetry badges
                    let top_pill = Rect::from_center_size(Pos2::new(c.x, rect.top() + 24.0), Vec2::new(160.0, 28.0));
                    p.rect_filled(top_pill, CornerRadius::same(14), Color32::from_rgba_unmultiplied(10, 14, 28, 200));
                    p.rect_stroke(top_pill, CornerRadius::same(14), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 48)), egui::StrokeKind::Inside);
                    p.text(top_pill.center(), Align2::CENTER_CENTER, &date_short_upper, FontId::proportional(12.5), Color32::from_rgb(230, 240, 255));

                    let bot_txt = format!("{}  ·  {} {}", city_upper, temp_str, cond_str.to_uppercase());
                    let bot_pill = Rect::from_center_size(Pos2::new(c.x, rect.bottom() - 24.0), Vec2::new(290.0, 28.0));
                    p.rect_filled(bot_pill, CornerRadius::same(14), Color32::from_rgba_unmultiplied(10, 14, 28, 200));
                    p.rect_stroke(bot_pill, CornerRadius::same(14), Stroke::new(1.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 120)), egui::StrokeKind::Inside);
                    p.text(bot_pill.center(), Align2::CENTER_CENTER, bot_txt, FontId::proportional(12.5), accent);
                }

                ScreensaverStyle::TelemetryHud => {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(780.0, 288.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(22), Color32::from_rgba_unmultiplied(8, 13, 24, 208));

                    // Corner bracket reticles
                    let pad = 10.0_f32;
                    let arm = 24.0_f32;
                    let br = Stroke::new(2.4, accent);
                    let l = rect.left() + pad;
                    let r = rect.right() - pad;
                    let t = rect.top() + pad;
                    let b = rect.bottom() - pad;
                    p.line_segment([Pos2::new(l, t + arm), Pos2::new(l, t)], br);
                    p.line_segment([Pos2::new(l, t), Pos2::new(l + arm, t)], br);
                    p.line_segment([Pos2::new(r - arm, t), Pos2::new(r, t)], br);
                    p.line_segment([Pos2::new(r, t), Pos2::new(r, t + arm)], br);
                    p.line_segment([Pos2::new(l, b - arm), Pos2::new(l, b)], br);
                    p.line_segment([Pos2::new(l, b), Pos2::new(l + arm, b)], br);
                    p.line_segment([Pos2::new(r - arm, b), Pos2::new(r, b)], br);
                    p.line_segment([Pos2::new(r, b), Pos2::new(r, b - arm)], br);

                    // Wing dividers
                    let div_l = rect.left() + rect.width() * 0.27;
                    let div_r = rect.left() + rect.width() * 0.73;
                    let div_s = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 28));
                    p.line_segment([Pos2::new(div_l, rect.top() + 34.0), Pos2::new(div_l, rect.bottom() - 34.0)], div_s);
                    p.line_segment([Pos2::new(div_r, rect.top() + 34.0), Pos2::new(div_r, rect.bottom() - 34.0)], div_s);

                    // Left Wing: Circular Weather / Compass Gauge
                    let lc = Pos2::new((rect.left() + div_l) * 0.5, rect.center().y);
                    let gr = 72.0_f32;
                    for i in 0..36 {
                        let a = (i as f32 * 10.0).to_radians();
                        let maj = i % 9 == 0;
                        let len = if maj { 8.0 } else { 4.0 };
                        p.line_segment(
                            [Pos2::new(lc.x + a.cos() * (gr - len), lc.y + a.sin() * (gr - len)), Pos2::new(lc.x + a.cos() * gr, lc.y + a.sin() * gr)],
                            Stroke::new(if maj { 2.0 } else { 1.0 }, if maj { accent } else { Color32::from_rgba_unmultiplied(200, 220, 248, 70) }),
                        );
                    }
                    let t_frac = ((temp_val as f32 + 10.0) / 50.0).clamp(0.08, 1.0);
                    Self::draw_ss_arc(p, lc, gr - 12.0, 150.0, 240.0, Stroke::new(3.5, Color32::from_rgba_unmultiplied(255, 255, 255, 24)), 28);
                    Self::draw_ss_arc(p, lc, gr - 12.0, 150.0, 240.0 * t_frac, Stroke::new(3.5, accent), 24);
                    Self::draw_ss_weather_icon(p, lc + Vec2::new(0.0, -28.0), 11.0, accent);
                    p.text(lc + Vec2::new(0.0, 0.0), Align2::CENTER_CENTER, &temp_str, FontId::proportional(23.0), Color32::WHITE);
                    p.text(lc + Vec2::new(0.0, 20.0), Align2::CENTER_CENTER, &city_upper, FontId::proportional(10.0), accent);
                    p.text(lc + Vec2::new(0.0, 33.0), Align2::CENTER_CENTER, cond_str.to_uppercase(), FontId::proportional(8.8), Color32::from_rgba_unmultiplied(190, 208, 232, 185));

                    // Center Column: Clock + 30-segment Seconds Bar + Date
                    let cc = rect.center();
                    p.text(cc + Vec2::new(0.0, -64.0), Align2::CENTER_CENTER, "MANTICORE TELEMETRY", FontId::proportional(10.5), Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 215));
                    p.text(cc + Vec2::new(0.0, -14.0), Align2::CENTER_CENTER, &time_str, FontId::proportional(60.0), Color32::WHITE);
                    let segs = 30usize;
                    let bar_w = 270.0_f32;
                    let gap = 3.0_f32;
                    let seg_w = (bar_w - gap * (segs - 1) as f32) / segs as f32;
                    let lit = ((sec as f32 / 59.0) * segs as f32).round() as usize;
                    let bx0 = cc.x - bar_w * 0.5;
                    let by0 = cc.y + 30.0;
                    for i in 0..segs {
                        let sr = Rect::from_min_size(Pos2::new(bx0 + i as f32 * (seg_w + gap), by0), Vec2::new(seg_w, 8.0));
                        p.rect_filled(sr, CornerRadius::same(2), if i < lit { accent } else { Color32::from_rgba_unmultiplied(255, 255, 255, 28) });
                    }
                    p.text(cc + Vec2::new(0.0, 58.0), Align2::CENTER_CENTER, format!("{}  {}", date_short_upper, now.year()), FontId::proportional(14.0), Color32::from_rgb(216, 230, 248));

                    // Right Wing: Solar Day-Progress Horizon Curve + Micro Telemetry
                    let rc = Pos2::new((div_r + rect.right()) * 0.5, rect.center().y);
                    let arc_box = Rect::from_center_size(rc + Vec2::new(0.0, -24.0), Vec2::new(152.0, 82.0));
                    Self::draw_ss_horizon_arc(p, arc_box, day_frac, accent, accent2);
                    p.text(rc + Vec2::new(0.0, 26.0), Align2::CENTER_CENTER, format!("{day_pct}% DAY"), FontId::proportional(15.0), Color32::WHITE);
                    let net_lbl = if self.status.is_connected { self.status.network_type.to_uppercase() } else { "OFFLINE".to_string() };
                    let vpn_lbl = if self.status.is_vpn_active { "VPN" } else { "DIRECT" };
                    let hz_lbl = format!("{}HZ", self.display_hz.round() as u32);
                    p.text(rc + Vec2::new(0.0, 48.0), Align2::CENTER_CENTER, format!("{net_lbl} · {vpn_lbl} · {hz_lbl}"), FontId::proportional(9.5), accent);
                }

                ScreensaverStyle::GlassBento => {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(680.0, 368.0), Sense::hover());
                    let p = ui.painter();
                    let gap = 14.0_f32;
                    let top_h = (rect.height() - gap) * 0.52;
                    let bot_h = rect.height() - gap - top_h;
                    let top_l_w = (rect.width() - gap) * 0.596;
                    let bot_l_w = (rect.width() - gap) * 0.452;

                    let t1 = Rect::from_min_size(rect.min, Vec2::new(top_l_w, top_h));
                    let t2 = Rect::from_min_size(Pos2::new(t1.right() + gap, rect.top()), Vec2::new(rect.width() - gap - top_l_w, top_h));
                    let t3 = Rect::from_min_size(Pos2::new(rect.left(), t1.bottom() + gap), Vec2::new(bot_l_w, bot_h));
                    let t4 = Rect::from_min_size(Pos2::new(t3.right() + gap, t1.bottom() + gap), Vec2::new(rect.width() - gap - bot_l_w, bot_h));

                    let draw_bento_card = |r: Rect, rim_col: Color32| {
                        p.rect_filled(r, CornerRadius::same(24), Color32::from_rgba_unmultiplied(15, 21, 38, 212));
                        p.rect_stroke(r, CornerRadius::same(24), Stroke::new(1.3, Color32::from_rgba_unmultiplied(255, 255, 255, 76)), egui::StrokeKind::Inside);
                        p.line_segment(
                            [Pos2::new(r.left() + 24.0, r.top() + 1.0), Pos2::new(r.right() - 24.0, r.top() + 1.0)],
                            Stroke::new(1.2, Color32::from_rgba_unmultiplied(rim_col.r(), rim_col.g(), rim_col.b(), 120)),
                        );
                    };

                    // Tile 1: Hero Oversized Clock + Date
                    draw_bento_card(t1, accent);
                    p.text(Pos2::new(t1.left() + 24.0, t1.top() + 62.0), Align2::LEFT_CENTER, format!("{hh}:{mm}"), FontId::proportional(74.0), Color32::WHITE);
                    p.text(Pos2::new(t1.left() + 236.0, t1.top() + 74.0), Align2::LEFT_CENTER, format!(":{ss}"), FontId::proportional(26.0), accent);
                    p.text(Pos2::new(t1.left() + 24.0, t1.bottom() - 28.0), Align2::LEFT_CENTER, now.format("%A, %d %B").to_string(), FontId::proportional(17.0), Color32::from_rgba_unmultiplied(214, 228, 248, 220));

                    // Tile 2: Weather Card
                    draw_bento_card(t2, accent2);
                    Self::draw_ss_weather_icon(p, Pos2::new(t2.left() + 44.0, t2.top() + 46.0), 22.0, accent);
                    p.text(Pos2::new(t2.right() - 22.0, t2.top() + 48.0), Align2::RIGHT_CENTER, &temp_str, FontId::proportional(40.0), Color32::WHITE);
                    p.text(Pos2::new(t2.left() + 22.0, t2.bottom() - 48.0), Align2::LEFT_CENTER, &cond_str, FontId::proportional(16.0), Color32::from_rgb(236, 244, 255));
                    p.text(Pos2::new(t2.left() + 22.0, t2.bottom() - 24.0), Align2::LEFT_CENTER, &self.config.weather_city, FontId::proportional(13.0), accent);

                    // Tile 3: Live Current-Month Mini Calendar
                    draw_bento_card(t3, accent);
                    let year = now.year();
                    let month = now.month();
                    let today = now.day();
                    let first_day = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or_else(|| now.date_naive());
                    let next_month_first = if month == 12 {
                        NaiveDate::from_ymd_opt(year + 1, 1, 1)
                    } else {
                        NaiveDate::from_ymd_opt(year, month + 1, 1)
                    }
                    .unwrap_or(first_day);
                    let total_days = next_month_first.signed_duration_since(first_day).num_days().clamp(28, 31) as u32;
                    let start_dow = first_day.weekday().num_days_from_monday();

                    p.text(Pos2::new(t3.left() + 18.0, t3.top() + 20.0), Align2::LEFT_CENTER, now.format("%B %Y").to_string().to_uppercase(), FontId::proportional(10.5), accent);
                    let col_w = (t3.width() - 32.0) / 7.0;
                    for (ci, h) in ["M", "T", "W", "T", "F", "S", "S"].iter().enumerate() {
                        p.text(
                            Pos2::new(t3.left() + 16.0 + (ci as f32 + 0.5) * col_w, t3.top() + 38.0),
                            Align2::CENTER_CENTER,
                            *h,
                            FontId::proportional(9.5),
                            Color32::from_rgba_unmultiplied(172, 192, 222, 170),
                        );
                    }
                    let rows_cnt = ((start_dow + total_days + 6) / 7).min(6);
                    let row_h = (t3.height() - 56.0) / rows_cnt.max(1) as f32;
                    for r in 0..rows_cnt {
                        for col in 0..7u32 {
                            let idx = r * 7 + col;
                            if idx >= start_dow {
                                let d = idx - start_dow + 1;
                                if d <= total_days {
                                    let cell_c = Pos2::new(
                                        t3.left() + 16.0 + (col as f32 + 0.5) * col_w,
                                        t3.top() + 50.0 + (r as f32 + 0.5) * row_h,
                                    );
                                    let is_today = d == today;
                                    if is_today {
                                        p.circle_filled(cell_c, 8.5, accent);
                                    }
                                    p.text(
                                        cell_c,
                                        Align2::CENTER_CENTER,
                                        d.to_string(),
                                        FontId::proportional(9.5),
                                        if is_today { Color32::from_rgb(8, 12, 24) } else { Color32::from_rgba_unmultiplied(224, 236, 252, 210) },
                                    );
                                }
                            }
                        }
                    }

                    // Tile 4: Daylight / Solar Horizon Arc
                    draw_bento_card(t4, accent2);
                    p.text(Pos2::new(t4.left() + 20.0, t4.top() + 22.0), Align2::LEFT_CENTER, format!("DAYLIGHT · {day_pct}%"), FontId::proportional(11.0), accent);
                    p.text(
                        Pos2::new(t4.right() - 20.0, t4.top() + 22.0),
                        Align2::RIGHT_CENTER,
                        if (6..=18).contains(&hour) { "DAY CYCLE" } else { "NIGHT CYCLE" },
                        FontId::proportional(10.0),
                        Color32::from_rgba_unmultiplied(195, 212, 238, 180),
                    );
                    let solar_rect = Rect::from_min_max(Pos2::new(t4.left() + 18.0, t4.top() + 36.0), Pos2::new(t4.right() - 18.0, t4.bottom() - 32.0));
                    Self::draw_ss_horizon_arc(p, solar_rect, day_frac, accent, accent2);
                    p.text(Pos2::new(t4.left() + 20.0, t4.bottom() - 18.0), Align2::LEFT_CENTER, "00:00", FontId::proportional(10.0), Color32::from_rgba_unmultiplied(180, 198, 224, 165));
                    p.text(Pos2::new(t4.center().x, t4.bottom() - 18.0), Align2::CENTER_CENTER, "12:00", FontId::proportional(10.0), Color32::from_rgba_unmultiplied(180, 198, 224, 165));
                    p.text(Pos2::new(t4.right() - 20.0, t4.bottom() - 18.0), Align2::RIGHT_CENTER, "24:00", FontId::proportional(10.0), Color32::from_rgba_unmultiplied(180, 198, 224, 165));
                }
            });
    }
}

impl eframe::App for AstryxTvApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let trim_level = bridge::take_trim_memory_level();
        if trim_level > 0 {
            self.trim_memory_caches(trim_level);
        }
        if bridge::is_paused() {
            if !self.was_paused {
                self.was_paused = true;
                // Proactively drop GPU wallpaper & trim off-screen icon textures when backgrounded
                self.trim_memory_caches(20);
            }
            return;
        }
        let resumed = bridge::take_resumed();
        if self.was_paused || resumed {
            self.was_paused = false;
            // Returning from another app/video must always land on Home with a fresh idle timer
            self.last_input_at = Instant::now();
            self.ambient_active = false;
            if self.wallpaper_tex.is_none() && !self.active_scene().is_procedural_shader() {
                self.ensure_wallpaper(ctx.clone());
            }
        }
        let frame_start = Instant::now();
        if self.last_frame_was_paced_anim {
            let dt_ms = frame_start
                .saturating_duration_since(self.last_frame_start)
                .as_secs_f32()
                * 1000.0;
            if (2.0..=150.0).contains(&dt_ms) {
                self.frame_time_ms_ema = self.frame_time_ms_ema * 0.85 + dt_ms * 0.15;
            }
        }
        self.drain_messages(ctx);

        // Instant refresh when any app is installed, updated, or uninstalled
        if bridge::take_packages_changed() {
            self.pending_apps_refresh = false;
            self.invalidate_icon_cache();
            self.spawn_load_apps(ctx.clone());
        }

        // Instant refresh on network/VPN change or Activity resume + 3s fallback poll
        let status_changed = bridge::take_status_refresh_requested();
        if status_changed || self.last_status_poll.elapsed() > Duration::from_secs(3) {
            self.spawn_load_status(ctx.clone());
            if status_changed && self.pending_apps_refresh {
                self.pending_apps_refresh = false;
                self.spawn_load_apps(ctx.clone());
            }
        }
        if self.last_weather_poll.elapsed() > Duration::from_secs(900) {
            self.spawn_load_weather(ctx.clone());
        }
        // Auto-refresh Live Satellite wallpapers (Live UK Sat / Live Earth) every 10 minutes
        let cur_scene = self.active_scene();
        if matches!(cur_scene, WeatherScene::LiveUkSat | WeatherScene::LiveEarth)
            && self.last_sat_refresh.elapsed() > Duration::from_secs(600)
        {
            self.last_sat_refresh = Instant::now();
            self.invalidate_wallpaper();
            self.ensure_wallpaper(ctx.clone());
        }

        self.update_clock_cache();
        let screen = ctx.screen_rect();
        let bg_needs_anim = self.draw_background(ctx, screen);

        // Execute configured Startup Option (chosen app / last app / TV HDMI input) with cancel-on-BACK
        if self.startup_pending {
            let cancel = bridge::take_back_pressed()
                || ctx.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Backspace));
            if cancel {
                self.startup_pending = false;
                self.show_toast("Startup auto-launch cancelled");
            } else if self.startup_started_at.elapsed()
                >= Duration::from_secs(self.config.startup_delay_secs as u64)
            {
                self.startup_pending = false;
                match self.config.startup_mode {
                    StartupMode::Home => {}
                    StartupMode::LaunchApp => {
                        let pkg = self.config.startup_app_pkg.clone();
                        if !pkg.is_empty() {
                            self.launch_app(&pkg);
                        }
                    }
                    StartupMode::LastUsedApp => {
                        if let Some(pkg) = self.config.recents.first().cloned() {
                            self.launch_app(&pkg);
                        }
                    }
                    StartupMode::HdmiInput => {
                        bridge::open_tv_inputs();
                    }
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }

        // Pressing the TV remote HOME button dismisses any active modal/screensaver and returns cleanly to Home.
        // Handled BEFORE the ambient idle check so Home always wakes/returns to Home instead of being skipped.
        let home_pressed = bridge::take_home_pressed();
        if home_pressed {
            self.modal_stack.clear();
            self.modal = ActiveModal::None;
            self.modal_close_focused = false;
            self.active_folder_idx = None;
            self.ambient_active = false;
            self.last_input_at = Instant::now();
        }

        // Track user input for Ambient Clock Screensaver auto-idle
        let had_input = home_pressed
            || ctx.input(|i| {
                !i.events.is_empty()
                    || i.pointer.any_pressed()
                    || i.pointer.any_released()
            })
            || (self.ambient_active && (bridge::take_back_pressed() || bridge::take_menu_pressed()));
        if had_input {
            self.last_input_at = Instant::now();
            if self.ambient_active {
                self.ambient_active = false;
                self.apply_frame_pacing(ctx, frame_start, true, false, false);
                return;
            }
        } else if !self.ambient_active
            && self.modal == ActiveModal::None
            && self.config.ambient_timeout_secs > 0
            && self.last_input_at.elapsed().as_secs() >= self.config.ambient_timeout_secs as u64
        {
            self.ambient_active = true;
        }

        // Ambient Clock Screensaver Mode (centered clock + smooth live backdrop if animated)
        if self.ambient_active {
            self.draw_ambient_screensaver(ctx);
            if bg_needs_anim {
                self.adaptive_bg_fps = self.compute_optimal_bg_fps(false);
            }
            self.apply_frame_pacing(ctx, frame_start, false, bg_needs_anim, !bg_needs_anim);
            return;
        }

        let visible = Arc::clone(&self.cached_visible);
        let favs = Arc::clone(&self.cached_favs);

        // Handle D-pad keys on home screen when no modal is open
        if self.modal == ActiveModal::None {
            self.handle_home_keys(ctx, &favs, &visible);
        }

        if self.config.layout_style == LayoutStyle::Zenith {
            self.draw_zenith_home(ctx, &visible);
        } else {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(28, 18)))
            .show(ctx, |ui| {
                self.draw_top_dock(ui, ctx);
                self.draw_hero_header(ui);

                let icon_d = self.config.icon_size.px();
                let tile_w = icon_d + 30.0;
                let tile_h = if self.config.show_labels {
                    icon_d + 44.0
                } else {
                    icon_d + 24.0
                };
                let avail_w = ui.available_width().max(tile_w);
                let cols = ((avail_w / (tile_w + 10.0)).floor() as usize).clamp(3, 10);
                self.last_grid_cols = cols;

                let row_step = tile_h + 9.0;
                let fav_h = if favs.is_empty() {
                    0.0
                } else {
                    let fav_rows = favs.len().div_ceil(cols).max(1) as f32;
                    18.0 + 6.0 + fav_rows * (tile_h + 10.0) + 14.0
                };
                let app_rows = if visible.is_empty() {
                    1.0
                } else {
                    visible.len().div_ceil(cols) as f32
                };
                let content_h = fav_h + app_rows * row_step;
                let screen_h = ctx.screen_rect().height();
                let scroll_top = ui.cursor().top();
                let centered_top = screen_h * 0.50 - content_h * 0.5;
                let top_pad = (centered_top - scroll_top).max(0.0);

                let mut to_launch: Option<String> = None;
                let mut to_context: Option<String> = None;

                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if top_pad > 0.0 {
                            ui.add_space(top_pad);
                        }

                        // Pinned Favorites Row (only if non-empty)
                        if !favs.is_empty() {
                            ui.label(
                                RichText::new("PINNED FAVORITES")
                                    .font(FontId::proportional(12.5))
                                    .strong()
                                    .color(Color32::from_rgba_unmultiplied(230, 238, 250, 210)),
                            );
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
                                for (idx, app) in favs.iter().enumerate() {
                                    let (clicked, rclick) = self.draw_app_tile(
                                        ui,
                                        ctx,
                                        app,
                                        FocusTarget::Fav(idx),
                                        tile_w,
                                        icon_d,
                                    );
                                    if clicked {
                                        self.focus = FocusTarget::Fav(idx);
                                        to_launch = Some(app.package_name.clone());
                                    } else if rclick {
                                        self.focus = FocusTarget::Fav(idx);
                                        to_context = Some(app.package_name.clone());
                                    }
                                }
                            });
                            ui.add_space(14.0);
                        }

                        // All Apps Grid (no categories)

                        if visible.is_empty() {
                            ui.label(
                                RichText::new("Loading installed Android TV apps...")
                                    .font(FontId::proportional(15.0))
                                    .color(Color32::from_rgb(200, 214, 235)),
                            );
                        } else {
                            for (row_idx, chunk) in visible.chunks(cols).enumerate() {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    for (c_idx, app) in chunk.iter().enumerate() {
                                        let idx = row_idx * cols + c_idx;
                                        let (clicked, rclick) = self.draw_app_tile(
                                            ui,
                                            ctx,
                                            app,
                                            FocusTarget::App(idx),
                                            tile_w,
                                            icon_d,
                                        );
                                        if clicked {
                                            self.focus = FocusTarget::App(idx);
                                            to_launch = Some(app.package_name.clone());
                                        } else if rclick {
                                            self.focus = FocusTarget::App(idx);
                                            to_context = Some(app.package_name.clone());
                                        }
                                    }
                                });
                                ui.add_space(6.0);
                            }
                        }

                        ui.add_space(36.0);
                    });

                if let Some(pkg) = to_launch {
                    self.launch_app(&pkg);
                }
                if let Some(pkg) = to_context {
                    self.open_modal(ActiveModal::AppContext(pkg));
                }
            });
        }

        // Interactive Clear RAM & Live Status Pill (bottom-left, D-pad Down from apps to focus!)
        let mut do_clear_ram = false;
        let mut do_play_pause = false;
        let mut do_open_cast = false;
        {
            let accent = self.config.accent();
            let ram_focused = self.modal == ActiveModal::None && self.focus == FocusTarget::RamPill;

            egui::Area::new(egui::Id::new("live_status_pill"))
                .anchor(Align2::LEFT_BOTTOM, Vec2::new(24.0, -12.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        // Interactive Clear RAM Icon Button (microchip vector icon)
                        let pill_fill = if ram_focused {
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 88)
                        } else {
                            Color32::from_rgba_unmultiplied(12, 16, 28, 175)
                        };
                        let pill_stroke = if ram_focused {
                            Stroke::new(2.0_f32, accent)
                        } else {
                            Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 36),
                            )
                        };
                        let resp = egui::Frame::NONE
                            .fill(pill_fill)
                            .stroke(pill_stroke)
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::symmetric(6, 4))
                            .show(ui, |ui| {
                                let (ir, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                Self::draw_setting_icon(
                                    ui.painter(),
                                    ir.center(),
                                    101,
                                    if ram_focused { Color32::WHITE } else { accent },
                                );
                            })
                            .response
                            .interact(Sense::click());
                        if resp.clicked() {
                            self.focus = FocusTarget::RamPill;
                            do_clear_ram = true;
                        }

                        // Live AirPlay / Cast Active Pill (clickable to open Cast Hub)
                        let ap_pill = self.airplay.snapshot();
                        if ap_pill.audio_active || self.cast_playback.active {
                            let cast_lbl = if ap_pill.audio_active {
                                if ap_pill.now_playing_title.is_empty() {
                                    "AirPlay Audio Active".to_string()
                                } else {
                                    format!("AirPlay · {}", ap_pill.now_playing_title)
                                }
                            } else {
                                format!("{} · {}", self.cast_playback.source, self.cast_playback.title)
                            };
                            let c_resp = egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 54))
                                .stroke(Stroke::new(1.2_f32, Color32::from_rgb(52, 211, 153)))
                                .corner_radius(CornerRadius::same(14))
                                .inner_margin(egui::Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(cast_lbl)
                                            .font(FontId::proportional(11.5))
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                })
                                .response
                                .interact(Sense::click());
                            if c_resp.clicked() {
                                do_open_cast = true;
                            }
                        }

                        // Live Now Playing Pill (clickable to Play/Pause active media)
                        if self.config.show_now_playing && self.is_music_active {
                            let np_resp = egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    58,
                                ))
                                .stroke(Stroke::new(1.2_f32, accent))
                                .corner_radius(CornerRadius::same(14))
                                .inner_margin(egui::Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("♫ Now Playing · Play/Pause")
                                            .font(FontId::proportional(11.5))
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                })
                                .response
                                .interact(Sense::click());
                            if np_resp.clicked() {
                                do_play_pause = true;
                            }
                        }

                        // Compact Live Network & VPN Icon Pill (when enabled in Settings)
                        if self.config.show_status_pill {
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(10, 14, 24, 155))
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 26),
                                ))
                                .corner_radius(CornerRadius::same(14))
                                .inner_margin(egui::Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let net_c = if self.status.is_connected {
                                            Color32::from_rgb(52, 211, 153)
                                        } else {
                                            Color32::from_rgb(248, 113, 113)
                                        };
                                        let (net_r, _) =
                                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                        Self::draw_dock_icon(ui.painter(), net_r.center(), 0, net_c);
                                        if !self.status.is_connected {
                                            ui.painter().line_segment(
                                                [
                                                    net_r.center() + Vec2::new(-6.0, 5.5),
                                                    net_r.center() + Vec2::new(6.0, -5.5),
                                                ],
                                                Stroke::new(1.8_f32, net_c),
                                            );
                                        }

                                        let vpn_c = if self.status.is_vpn_active {
                                            Color32::from_rgb(52, 211, 153)
                                        } else {
                                            Color32::from_rgb(248, 113, 113)
                                        };
                                        let (vpn_r, _) =
                                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                        Self::draw_dock_icon(ui.painter(), vpn_r.center(), 1, vpn_c);
                                    });
                                });
                        }
                    });
                });
        }
        if do_clear_ram {
            self.spawn_clear_ram(ctx.clone());
        }
        if do_play_pause {
            bridge::media_play_pause();
            self.show_toast("Toggled Play / Pause");
        }
        if do_open_cast {
            self.local_ip = bridge::get_local_ip();
            bridge::refresh_google_cast_discovery();
            self.spawn_refresh_cast_env(ctx.clone());
            self.open_modal(ActiveModal::CastHub);
        }

        // Active modal overlay
        self.render_modals(ctx, &visible);

        // In-launcher FPS Meter Pill fallback (only shown if system-wide overlay isn't active yet)
        if self.config.show_fps_meter && !self.fps_overlay_active && self.config.overlay_flags() != 0 {
            let fps_val = self.fps_current.round() as u32;
            let target_cmp = if bg_needs_anim && self.config.auto_bg_fps {
                self.adaptive_bg_fps.min(self.display_hz)
            } else {
                self.display_hz
            };
            let dot_c = if !self.config.overlay_show_fps {
                Color32::from_rgb(56, 189, 248)
            } else if self.fps_current >= (target_cmp - 4.0).max(20.0) {
                Color32::from_rgb(52, 211, 153)
            } else if self.fps_current >= 20.0 {
                Color32::from_rgb(251, 191, 36)
            } else {
                Color32::from_rgb(248, 113, 113)
            };

            let mut parts: Vec<String> = Vec::new();
            if self.config.overlay_show_fps {
                parts.push(format!("{fps_val} FPS"));
            }
            if self.config.overlay_show_hz {
                parts.push(format!(
                    "{:.0}Hz{}",
                    self.display_hz,
                    if self.config.allow_vrr && self.vrr_supported {
                        " VRR"
                    } else {
                        ""
                    }
                ));
            }
            if self.config.overlay_show_ram {
                parts.push(format!("RAM {} MB", self.status.ram_free_mb));
            }
            let hud_txt = if parts.is_empty() {
                "HUD LIVE".to_string()
            } else {
                parts.join("  ·  ")
            };

            egui::Area::new(egui::Id::new("fps_meter_pill"))
                .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 18.0))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(12, 16, 28, 212))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(255, 255, 255, 42),
                        ))
                        .corner_radius(CornerRadius::same(16))
                        .inner_margin(egui::Margin::symmetric(12, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let (dr, _) =
                                    ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                                ui.painter().circle_filled(dr.center(), 3.2, dot_c);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(hud_txt)
                                            .font(FontId::proportional(11.5))
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .extend(),
                                );
                            });
                        });
                });
        }

        // Toast notification (single-line auto-sized frosted pill, clear of top bar & bottom dock)
        if let Some((msg, at)) = &self.toast {
            let elapsed = at.elapsed();
            if elapsed < Duration::from_secs(3) {
                let accent = self.config.accent();
                let fade = if elapsed.as_secs_f32() > 2.65 {
                    ((3.0 - elapsed.as_secs_f32()) / 0.35).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let bg_a = (232.0 * fade) as u8;
                let st_a = (255.0 * fade) as u8;
                let tx_a = (255.0 * fade) as u8;

                egui::Area::new(egui::Id::new("toast"))
                    .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 74.0))
                    .order(egui::Order::Tooltip)
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(12, 16, 28, bg_a))
                            .stroke(Stroke::new(
                                1.5_f32,
                                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), st_a),
                            ))
                            .corner_radius(CornerRadius::same(18))
                            .inner_margin(egui::Margin::symmetric(18, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let (dr, _) =
                                        ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        dr.center(),
                                        3.8,
                                        Color32::from_rgba_unmultiplied(
                                            accent.r(),
                                            accent.g(),
                                            accent.b(),
                                            st_a,
                                        ),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(msg)
                                                .font(FontId::proportional(13.5))
                                                .strong()
                                                .color(Color32::from_rgba_unmultiplied(
                                                    255, 255, 255, tx_a,
                                                )),
                                        )
                                        .extend(),
                                    );
                                });
                            });
                    });
            } else {
                self.toast = None;
            }
        }

        let resting_focus_anim = self.modal == ActiveModal::None
            && !self.config.lightweight_mode
            && ((self.config.focus_anim != FocusAnimStyle::Minimal
                && matches!(self.focus, FocusTarget::App(_)))
                || matches!(self.focus, FocusTarget::Dock(_)));
        self.adaptive_bg_fps = self.compute_optimal_bg_fps(resting_focus_anim);
        let toast_fading = self
            .toast
            .as_ref()
            .map(|(_, at)| at.elapsed().as_secs_f32() > 2.6)
            .unwrap_or(false);
        let had_ui_input = ctx.input(|i| !i.events.is_empty() || i.pointer.any_down());
        let dock_target = if self.modal == ActiveModal::None
            && matches!(self.focus, FocusTarget::Dock(_))
        {
            1.0_f32
        } else {
            0.0_f32
        };
        let dock_pill_animating = (dock_target - self.dock_pill_pos).abs() > 0.0015
            || self.dock_pill_vel.abs() > 0.005;
        let wants_high_fps = had_ui_input
            || dock_pill_animating
            || self.last_input_at.elapsed() < Duration::from_millis(1500)
            || self.focus_changed
            || self.focus_changed_at.elapsed() < Duration::from_millis(420)
            || (self.modal != ActiveModal::None
                && self.modal_opened_at.elapsed() < Duration::from_millis(450))
            || toast_fading;
        self.apply_frame_pacing(
            ctx,
            frame_start,
            wants_high_fps,
            bg_needs_anim || resting_focus_anim,
            false,
        );
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(gl) = gl {
            if let Ok(mut r) = self.shader_wallpapers.lock() {
                r.destroy(gl);
            }
        }
    }
}
