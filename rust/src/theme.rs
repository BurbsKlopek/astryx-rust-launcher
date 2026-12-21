use egui::Color32;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AstryxThemeId {
    Gothic,
    Neutral,
    Y2k,
    Matcha,
}

impl AstryxThemeId {
    pub const ALL: [Self; 4] = [Self::Gothic, Self::Neutral, Self::Y2k, Self::Matcha];

    pub fn label(self) -> &'static str {
        match self {
            Self::Gothic => "Manticore Gothic",
            Self::Neutral => "Manticore Neutral",
            Self::Y2k => "Manticore Y2K",
            Self::Matcha => "Manticore Matcha",
        }
    }

    pub fn surface_tint(self) -> [u8; 3] {
        match self {
            Self::Gothic => [14, 16, 28],
            Self::Neutral => [18, 20, 26],
            Self::Y2k => [14, 22, 38],
            Self::Matcha => [14, 24, 20],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatherScene {
    Auto,
    ClearDay,
    Golden,
    ClearNight,
    Cloudy,
    Fog,
    Rain,
    Storm,
    Snow,
    LiveUkSat,
    LiveEarth,
    AuroraBorealis,
    LiquidMesh,
    DeepSpace,
    OceanCaustics,
    SolarPlasma,
    CyberGrid,
    BiolumWave,
    CustomLocal,
}

impl WeatherScene {
    pub const ALL: [Self; 19] = [
        Self::Auto,
        Self::ClearDay,
        Self::Golden,
        Self::ClearNight,
        Self::Cloudy,
        Self::Fog,
        Self::Rain,
        Self::Storm,
        Self::Snow,
        Self::LiveUkSat,
        Self::LiveEarth,
        Self::AuroraBorealis,
        Self::LiquidMesh,
        Self::DeepSpace,
        Self::OceanCaustics,
        Self::SolarPlasma,
        Self::CyberGrid,
        Self::BiolumWave,
        Self::CustomLocal,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Live)",
            Self::ClearDay => "Clear Day",
            Self::Golden => "Golden Hour",
            Self::ClearNight => "Starry Night",
            Self::Cloudy => "Cloudy",
            Self::Fog => "Fog",
            Self::Rain => "Rain",
            Self::Storm => "Storm",
            Self::Snow => "Snow",
            Self::LiveUkSat => "Live UK Sat",
            Self::LiveEarth => "Live Earth",
            Self::AuroraBorealis => "Aurora Shader",
            Self::LiquidMesh => "Liquid Mesh",
            Self::DeepSpace => "Deep Space",
            Self::OceanCaustics => "Abyssal Caustics",
            Self::SolarPlasma => "Solar Corona",
            Self::CyberGrid => "Synthwave Grid",
            Self::BiolumWave => "Silk Ribbons",
            Self::CustomLocal => "Custom 4K Photo",
        }
    }

    pub fn is_procedural_shader(self) -> bool {
        matches!(
            self,
            Self::AuroraBorealis
                | Self::LiquidMesh
                | Self::DeepSpace
                | Self::OceanCaustics
                | Self::SolarPlasma
                | Self::CyberGrid
                | Self::BiolumWave
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StartupMode {
    #[default]
    Home,
    LaunchApp,
    LastUsedApp,
    HdmiInput,
}

impl StartupMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Stay on Home",
            Self::LaunchApp => "Open Chosen App",
            Self::LastUsedApp => "Resume Last App",
            Self::HdmiInput => "TV / HDMI Input",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Home => Self::LaunchApp,
            Self::LaunchApp => Self::LastUsedApp,
            Self::LastUsedApp => Self::HdmiInput,
            Self::HdmiInput => Self::Home,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppFolder {
    pub name: String,
    pub packages: Vec<String>,
}

pub const WEATHER_CITY_PRESETS: [(&str, f64, f64); 7] = [
    ("London · UK", 51.5074, -0.1278),
    ("Birmingham · UK", 52.4862, -1.8904),
    ("Manchester · UK", 53.4808, -2.2426),
    ("Edinburgh · UK", 55.9533, -3.1883),
    ("Bristol · UK", 51.4545, -2.5879),
    ("New York · US", 40.7128, -74.0060),
    ("Tokyo · JP", 35.6762, 139.6503),
];

pub const AIRPLAY_NAME_PRESETS: [&str; 5] = [
    "Manticore TV",
    "Living Room TV",
    "Google Streamer",
    "Cinema Room",
    "Bedroom TV",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconSize {
    Compact,
    Standard,
    Large,
}

impl IconSize {
    pub fn px(self) -> f32 {
        match self {
            Self::Compact => 62.0,
            Self::Standard => 74.0,
            Self::Large => 88.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Standard => "Standard",
            Self::Large => "Large",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortOrder {
    Alpha,
    Recent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LayoutStyle {
    #[default]
    Zenith,
    Classic,
}

impl LayoutStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Zenith => "Zenith Horizon",
            Self::Classic => "Classic Grid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SettingsViewMode {
    #[default]
    Grid,
    List,
}

impl SettingsViewMode {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Grid => "Grid Cards",
            Self::List => "Compact List",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FocusAnimStyle {
    #[default]
    KineticRipple,
    MagneticWave,
    AmbientGlow,
    BreathingHalo,
    Minimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScreensaverStyle {
    #[default]
    #[serde(alias = "Classic")]
    Astrolabe,
    #[serde(alias = "GlassCard")]
    FlipClock,
    #[serde(alias = "MinimalClock")]
    Orrery,
    #[serde(alias = "EditorialSplit")]
    TelemetryHud,
    #[serde(alias = "NeonRing")]
    GlassBento,
}

impl ScreensaverStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Astrolabe => "Astrolabe Chronometer",
            Self::FlipClock => "Split-Flap Flip Clock",
            Self::Orrery => "Celestial Orrery",
            Self::TelemetryHud => "Telemetry HUD",
            Self::GlassBento => "Liquid Glass Bento",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Astrolabe => Self::FlipClock,
            Self::FlipClock => Self::Orrery,
            Self::Orrery => Self::TelemetryHud,
            Self::TelemetryHud => Self::GlassBento,
            Self::GlassBento => Self::Astrolabe,
        }
    }

    pub fn from_name_or_legacy(raw: &str) -> Self {
        match raw.trim() {
            "Astrolabe" | "Classic" => Self::Astrolabe,
            "FlipClock" | "GlassCard" => Self::FlipClock,
            "Orrery" | "MinimalClock" => Self::Orrery,
            "TelemetryHud" | "EditorialSplit" => Self::TelemetryHud,
            "GlassBento" | "NeonRing" => Self::GlassBento,
            _ => Self::Astrolabe,
        }
    }
}

impl FocusAnimStyle {
    pub const ALL: [Self; 5] = [
        Self::KineticRipple,
        Self::MagneticWave,
        Self::AmbientGlow,
        Self::BreathingHalo,
        Self::Minimal,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::KineticRipple => "Kinetic Ripple",
            Self::MagneticWave => "Magnetic Wave",
            Self::AmbientGlow => "Ambient Glow",
            Self::BreathingHalo => "Breathing Halo",
            Self::Minimal => "Minimal",
        }
    }
}

fn sanitize_config_text(s: &str, max_chars: usize) -> String {
    s.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_string_list(items: &[String], max_items: usize, max_chars: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if out.len() >= max_items {
            break;
        }
        let clean = sanitize_config_text(item, max_chars);
        if !clean.is_empty() && seen.insert(clean.clone()) {
            out.push(clean);
        }
    }
    out
}

fn default_true() -> bool {
    true
}

fn default_city() -> String {
    "London · UK".to_string()
}

fn default_lat() -> f64 {
    51.5074
}

fn default_lon() -> f64 {
    -0.1278
}

fn default_ambient() -> u32 {
    180
}

fn default_startup_delay() -> u8 {
    2
}

fn default_airplay_name() -> String {
    "Manticore TV".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherConfig {
    pub astryx_theme: AstryxThemeId,
    pub weather_scene: WeatherScene,
    pub accent_idx: usize,
    pub menu_transparency: bool,
    pub menu_opacity: f32, // 0.35 .. 0.96
    #[serde(default)]
    pub bg_blur: u8, // 0 .. 5
    #[serde(default)]
    pub layout_style: LayoutStyle,
    #[serde(default)]
    pub settings_view: SettingsViewMode,
    #[serde(default)]
    pub focus_anim: FocusAnimStyle,
    #[serde(default = "default_true")]
    pub modal_pop_in: bool,
    #[serde(default = "default_true")]
    pub live_sky_motion: bool,
    #[serde(default = "default_true")]
    pub show_status_pill: bool,
    #[serde(default = "default_true")]
    pub weather_fx_overlay: bool,
    #[serde(default = "default_true")]
    pub auto_night_dim: bool,
    #[serde(default)]
    pub onboarding_done: bool,
    #[serde(default)]
    pub show_fps_meter: bool,
    #[serde(default = "default_true")]
    pub overlay_show_fps: bool,
    #[serde(default = "default_true")]
    pub overlay_show_hz: bool,
    #[serde(default = "default_true")]
    pub overlay_show_net: bool,
    #[serde(default)]
    pub overlay_show_ram: bool,
    #[serde(default = "default_true")]
    pub overlay_show_cpu: bool,
    #[serde(default = "default_true")]
    pub overlay_show_gpu: bool,
    #[serde(default = "default_city")]
    pub weather_city: String,
    #[serde(default = "default_lat")]
    pub weather_lat: f64,
    #[serde(default = "default_lon")]
    pub weather_lon: f64,
    #[serde(default = "default_ambient")]
    pub ambient_timeout_secs: u32,
    #[serde(default)]
    pub screensaver_style: ScreensaverStyle,
    #[serde(default)]
    pub auto_clear_ram_on_home: bool,
    #[serde(default = "default_true")]
    pub show_now_playing: bool,
    #[serde(default = "default_true")]
    pub web_companion_enabled: bool,
    #[serde(default)]
    pub custom_wallpaper_path: String,
    #[serde(default)]
    pub app_folders: Vec<AppFolder>,
    #[serde(default)]
    pub startup_mode: StartupMode,
    #[serde(default)]
    pub startup_app_pkg: String,
    #[serde(default = "default_startup_delay")]
    pub startup_delay_secs: u8,
    #[serde(default)]
    pub lightweight_mode: bool,
    #[serde(default = "default_true")]
    pub allow_vrr: bool,
    #[serde(default = "default_true")]
    pub auto_bg_fps: bool,
    pub icon_size: IconSize,
    pub sort_order: SortOrder,
    pub show_header: bool,
    pub show_weather: bool,
    pub show_labels: bool,
    pub clock_24h: bool,
    pub show_mobile_apps: bool,
    pub show_system_apps: bool,
    pub favorites: Vec<String>,
    pub hidden_apps: Vec<String>,
    pub recents: Vec<String>,
    #[serde(default)]
    pub custom_order: Vec<String>,
    #[serde(default)]
    pub custom_labels: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub cast_enabled: bool,
    #[serde(default = "default_true")]
    pub airplay_enabled: bool,
    #[serde(default)]
    pub airplay_video_enabled: bool,
    #[serde(default = "default_airplay_name")]
    pub airplay_name: String,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            astryx_theme: AstryxThemeId::Gothic,
            weather_scene: WeatherScene::LiveUkSat,
            accent_idx: 0,
            menu_transparency: true,
            menu_opacity: 0.72,
            bg_blur: 0,
            layout_style: LayoutStyle::Zenith,
            settings_view: SettingsViewMode::Grid,
            focus_anim: FocusAnimStyle::KineticRipple,
            modal_pop_in: true,
            live_sky_motion: true,
            show_status_pill: true,
            weather_fx_overlay: true,
            auto_night_dim: true,
            onboarding_done: false,
            show_fps_meter: false,
            overlay_show_fps: true,
            overlay_show_hz: true,
            overlay_show_net: true,
            overlay_show_ram: false,
            overlay_show_cpu: true,
            overlay_show_gpu: true,
            weather_city: default_city(),
            weather_lat: default_lat(),
            weather_lon: default_lon(),
            ambient_timeout_secs: default_ambient(),
            screensaver_style: ScreensaverStyle::Astrolabe,
            auto_clear_ram_on_home: false,
            show_now_playing: true,
            web_companion_enabled: true,
            custom_wallpaper_path: String::new(),
            app_folders: Vec::new(),
            startup_mode: StartupMode::Home,
            startup_app_pkg: String::new(),
            startup_delay_secs: default_startup_delay(),
            lightweight_mode: false,
            allow_vrr: true,
            auto_bg_fps: true,
            icon_size: IconSize::Standard,
            sort_order: SortOrder::Alpha,
            show_header: true,
            show_weather: true,
            show_labels: true,
            clock_24h: true,
            show_mobile_apps: true,
            show_system_apps: false,
            favorites: Vec::new(),
            hidden_apps: Vec::new(),
            recents: Vec::new(),
            custom_order: Vec::new(),
            custom_labels: HashMap::new(),
            cast_enabled: true,
            airplay_enabled: true,
            airplay_video_enabled: false,
            airplay_name: default_airplay_name(),
        }
    }
}

pub const ACCENT_PRESETS: [(&str, [u8; 3], [u8; 3]); 6] = [
    ("Sky Blue", [56, 189, 248], [168, 85, 247]),
    ("Violet", [168, 85, 247], [56, 189, 248]),
    ("Neon Rose", [244, 63, 94], [167, 139, 250]),
    ("Emerald", [16, 185, 129], [45, 212, 191]),
    ("Amber Gold", [245, 158, 11], [251, 113, 133]),
    ("Ice White", [226, 232, 240], [96, 165, 250]),
];

impl LauncherConfig {
    pub fn sanitized_for_export(&self) -> Self {
        self.clone()
    }

    pub fn sanitize(&mut self, cache_dir: &str, installed_apps: &[crate::bridge::TvAppInfo]) {
        self.accent_idx %= ACCENT_PRESETS.len();
        self.bg_blur = self.bg_blur.min(5);
        self.menu_opacity = if self.menu_opacity.is_finite() {
            self.menu_opacity.clamp(0.35, 0.96)
        } else {
            0.72
        };
        self.startup_delay_secs = self.startup_delay_secs.min(30);
        if !self.weather_lat.is_finite() || !(-90.0..=90.0).contains(&self.weather_lat) {
            self.weather_lat = default_lat();
        }
        if !self.weather_lon.is_finite() || !(-180.0..=180.0).contains(&self.weather_lon) {
            self.weather_lon = default_lon();
        }
        let clean_city: String = self
            .weather_city
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        self.weather_city = if clean_city.trim().is_empty() {
            default_city()
        } else {
            clean_city.trim().to_string()
        };
        let clean_ap: String = self
            .airplay_name
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(48)
            .collect();
        self.airplay_name = if clean_ap.trim().is_empty() {
            default_airplay_name()
        } else {
            clean_ap.trim().to_string()
        };

        if !self.custom_wallpaper_path.is_empty()
            && (cache_dir.is_empty()
                || !crate::weather::is_confined_regular_file(
                    &self.custom_wallpaper_path,
                    cache_dir,
                ))
        {
            self.custom_wallpaper_path.clear();
            if self.weather_scene == WeatherScene::CustomLocal {
                self.weather_scene = WeatherScene::Auto;
            }
        } else if self.custom_wallpaper_path.is_empty()
            && self.weather_scene == WeatherScene::CustomLocal
        {
            self.weather_scene = WeatherScene::Auto;
        }

        if !installed_apps.is_empty()
            && !self.startup_app_pkg.is_empty()
            && !installed_apps
                .iter()
                .any(|a| a.package_name == self.startup_app_pkg)
        {
            self.startup_app_pkg.clear();
            if self.startup_mode == StartupMode::LaunchApp {
                self.startup_mode = StartupMode::Home;
            }
        }

        self.favorites = sanitize_string_list(&self.favorites, 64, 128);
        self.hidden_apps = sanitize_string_list(&self.hidden_apps, 256, 128);
        self.recents = sanitize_string_list(&self.recents, 64, 128);
        self.custom_order = sanitize_string_list(&self.custom_order, 256, 128);

        let mut clean_labels = HashMap::new();
        for (k, v) in &self.custom_labels {
            if clean_labels.len() >= 256 {
                break;
            }
            let ck = sanitize_config_text(k, 128);
            let cv = sanitize_config_text(v, 64);
            if !ck.is_empty() && !cv.is_empty() {
                clean_labels.insert(ck, cv);
            }
        }
        self.custom_labels = clean_labels;

        let mut clean_folders = Vec::new();
        for folder in &self.app_folders {
            if clean_folders.len() >= 32 {
                break;
            }
            let mut fname = sanitize_config_text(&folder.name, 48);
            if fname.is_empty() {
                fname = "Folder".to_string();
            }
            let pkgs = sanitize_string_list(&folder.packages, 64, 128);
            clean_folders.push(AppFolder {
                name: fname,
                packages: pkgs,
            });
        }
        self.app_folders = clean_folders;
    }

    pub fn accent(&self) -> Color32 {
        let (_, rgb, _) = ACCENT_PRESETS[self.accent_idx % ACCENT_PRESETS.len()];
        Color32::from_rgb(rgb[0], rgb[1], rgb[2])
    }

    pub fn accent2(&self) -> Color32 {
        let (_, _, rgb) = ACCENT_PRESETS[self.accent_idx % ACCENT_PRESETS.len()];
        Color32::from_rgb(rgb[0], rgb[1], rgb[2])
    }

    pub fn modal_fill(&self) -> Color32 {
        let [r, g, b] = self.astryx_theme.surface_tint();
        let alpha = if self.menu_transparency {
            (self.menu_opacity.clamp(0.32, 0.96) * 255.0) as u8
        } else {
            246
        };
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }

    pub fn dock_fill(&self) -> Color32 {
        let [r, g, b] = self.astryx_theme.surface_tint();
        let alpha = if self.menu_transparency {
            ((self.menu_opacity - 0.14).clamp(0.28, 0.9) * 255.0) as u8
        } else {
            232
        };
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }

    pub fn overlay_flags(&self) -> i32 {
        let mut f = 0;
        if self.overlay_show_fps {
            f |= 1;
        }
        if self.overlay_show_hz {
            f |= 2;
        }
        if self.overlay_show_net {
            f |= 4;
        }
        if self.overlay_show_ram {
            f |= 8;
        }
        if self.overlay_show_cpu {
            f |= 16;
        }
        if self.overlay_show_gpu {
            f |= 32;
        }
        f
    }
}
