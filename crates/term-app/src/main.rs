#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod agent_alert;
mod agent_integration;
mod agent_usage;
mod browser;
mod markdown_html;
mod notify;
mod review;
mod terminal_mouse;
mod theme_picker;
mod updater;
mod win_backdrop;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use agent_alert::{AgentAlerts, AgentNotice, PaneView, scan_agents_without_redraw};
use agent_usage::{AgentUsageQuota, ProviderUsageOutcome};
use browser::{
    BrowserBounds, BrowserCallbacks, BrowserShortcut, EmbeddedBrowser, FloatingBrowserManager,
    floating_browser_shortcut, tab_display_title,
};
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Stroke, Vec2};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code as HotKeyCode, HotKey, Modifiers as HotKeyModifiers},
};
use markdown_html::{markdown_contains_mermaid, render_markdown_to_html};
use term_core::agent::{AgentStatus, PaneAgentState, detect_pane_agent, snapshot_visible_lines};
use term_core::config::{
    AppConfig, FloatingTerminalPosition, LeftDrawerMode, ResolvedTheme, THEME_PRESETS,
    UrlOpenTarget, find_theme,
};
use term_core::grid::{
    Cell, CursorStyle, GridSnapshot, MouseTracking, TerminalGrid, TerminalModes, Underline,
};
use term_core::input::{
    Action, DoubleTapDetector, GoToCommand, InputDecision, InputMode, InputRouter,
    KeyCode as CoreKeyCode, KeyEvent as CoreKeyEvent, KeyEventKind, Modifiers, PerformableContext,
};
use term_core::layout::{NavDirection, PaneId, Rect as CoreRect, SplitDirection, WorkspaceManager};
use term_core::mouse::{
    MouseAction, MouseButton as CoreMouseButton, MouseEvent as CoreMouseEvent, encode_mouse,
};
use term_core::pty::PtySession;
use term_core::url::HoveredLink;
use term_drawer::{
    DrawerEffect, DrawerItem, DrawerSection, DrawerSnapshot, fetch_plugin_snapshot,
    format_item_for_pane, invoke_plugin_action, validate_http_url,
};
use term_mux::{
    AgentInfo, MAX_IPC_REQUEST_BYTES, MUX_PROTOCOL_VERSION, MuxRequest, MuxResponse, PaneInfo,
    SpaceInfo, SpawnKind, ipc_addr, mux_server_addr, parse_authenticated_request,
    read_bounded_line, read_or_create_ipc_token, send_request, split_dir_for_spawn,
};
use term_render::{DrawGlyphCell, GlyphStr, TermTextRenderer, bg_from_rgb};
use terminal_mouse::{
    MouseSelection, PaneSelection, SelectionRelease, cell_in_rects, rect_contains_pos,
};
use winit::application::ApplicationHandler;
use winit::event::{
    ElementState, Ime, KeyEvent as WinitKeyEvent, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode as WinitKeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Window, WindowAttributes, WindowId, WindowLevel};

const LEFT_DRAWER_WIDTH: f32 = 240.0;
const LEFT_RAIL_WIDTH: f32 = 32.0;
const RIGHT_RAIL_WIDTH: f32 = 32.0;
const TAB_BAR_HEIGHT: f32 = 32.0;
/// macOS ではタイトルバーとタブバーを 1 本に統合する
const MACOS_TITLEBAR_HEIGHT: f32 = 32.0;
/// 信号機ボタン（閉じる/最小化/最大化）を避ける左余白
const MACOS_TRAFFIC_LIGHT_PAD: f32 = 76.0;
const RIGHT_DRAWER_WIDTH: f32 = 340.0;
const RIGHT_BROWSER_WIDTH: f32 = 560.0;
const DEFAULT_WINDOW_WIDTH: f64 = 1280.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 720.0;
const FLOATING_PANE_ID: PaneId = PaneId::MAX;
const QUICK_PANE_ID: PaneId = PaneId::MAX - 1;

fn parse_no_focus_flag(val: Option<&str>) -> bool {
    val.is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

fn no_focus_window_mode() -> bool {
    parse_no_focus_flag(std::env::var("CONDUCTTY_NO_FOCUS").ok().as_deref())
}

fn focus_window_if_allowed(window: &Window) {
    if !no_focus_window_mode() {
        window.focus_window();
    }
}

fn request_attention_if_allowed(window: &Window, kind: Option<winit::window::UserAttentionType>) {
    if !no_focus_window_mode() {
        window.request_user_attention(kind);
    }
}

#[derive(Debug)]
enum UserEvent {
    PtyOutput,
    PaneExited(PaneId),
    DrawerUpdated(DrawerSnapshot),
    FloatingPluginUpdated(usize, DrawerSnapshot),
    ReviewDiffLoaded(review::ReviewSnapshot),
    ReviewAiDone(Result<(), String>),
    AgentUsageUpdated(Vec<(&'static str, ProviderUsageOutcome)>),
    MuxDelta(Option<WorkspaceManager>, Vec<(PaneId, GridSnapshot)>),
    IpcRequest(MuxRequest, tokio::sync::oneshot::Sender<MuxResponse>),
    GlobalHotKey(u32),
    #[cfg(target_os = "macos")]
    NotificationClicked(PaneId),
    BrowserPageLoaded {
        tab_id: u64,
        url: String,
    },
    BrowserTitleChanged {
        tab_id: u64,
        title: String,
    },
    BrowserShortcut {
        tab_id: u64,
        shortcut: BrowserShortcut,
    },
}

struct PaneRuntime {
    pty: PtySession,
    grid: Arc<Mutex<TerminalGrid>>,
    last_size: (usize, usize),
}

struct QuickTerminalWindow {
    window: Arc<Window>,
    gpu: GpuState,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    runtime: PaneRuntime,
    has_focused: bool,
    modifiers: ModifiersState,
    cursor_pos: Pos2,
    cell_size: (f32, f32),
    term_rect: Option<CoreRect>,
    selection: Option<((usize, usize), (usize, usize))>,
    selecting: bool,
    hovered_link: Option<HoveredLink>,
    ime_preedit: Option<(String, Option<(usize, usize)>)>,
    keys_sent_to_pty: std::collections::HashSet<PhysicalKey>,
    wheel_pixel_acc: f64,
    wheel_line_acc: f64,
}

struct ReviewWindow {
    window: Arc<Window>,
    gpu: GpuState,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
}

fn panel_color([r, g, b]: [u8; 3], opacity: f32) -> Color32 {
    let a = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

fn rgb([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// go_to / キーバインド一覧など前面モーダルの背景。`background_opacity` に関係なく常に不透明。
fn opaque_modal_bg(bg: [u8; 3]) -> Color32 {
    rgb(bg)
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], k: f32) -> Color32 {
    rgb(std::array::from_fn(|i| {
        (a[i] as f32 + (b[i] as f32 - a[i] as f32) * k).round() as u8
    }))
}

/// テーマから導出したドロワー等の UI 配色（状態色: 橙/緑/赤などはテーマ非依存のまま）
#[derive(Clone, Copy)]
struct UiPalette {
    fg: Color32,
    muted: Color32,
    dim: Color32,
    accent: Color32,
    card: Color32,
    card_active: Color32,
    drawer: Color32,
}

impl UiPalette {
    fn new(t: &ResolvedTheme) -> Self {
        Self {
            fg: rgb(t.fg),
            muted: mix_rgb(t.bg, t.fg, 0.6),
            dim: mix_rgb(t.bg, t.fg, 0.45),
            accent: rgb(t.accent),
            card: rgb(t.card_bg),
            card_active: mix_rgb(t.card_bg, t.fg, 0.12),
            drawer: rgb(t.drawer_bg),
        }
    }
}

/// egui 標準ウィジェット（ボタン・入力欄・区切り線など）をテーマの明暗に合わせる
fn apply_theme_visuals(ctx: &egui::Context, theme: &ResolvedTheme) {
    let (egui_theme, mut v) = if theme.is_light() {
        (egui::Theme::Light, egui::Visuals::light())
    } else {
        (egui::Theme::Dark, egui::Visuals::dark())
    };
    v.panel_fill = rgb(theme.drawer_bg);
    v.window_fill = rgb(theme.drawer_bg);
    v.extreme_bg_color = rgb(theme.card_bg);
    v.hyperlink_color = rgb(theme.accent);
    ctx.set_theme(egui_theme);
    ctx.set_visuals_of(egui_theme, v);
}

enum RenderStatus {
    Ok,
    Reconfigure,
}

struct GpuState {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    egui_renderer: egui_wgpu::Renderer,
}

impl GpuState {
    fn new(
        window: Arc<Window>,
        rt: &tokio::runtime::Runtime,
        transparent: bool,
        families: &[String],
    ) -> Self {
        let size = window.inner_size();
        let instance_desc = if cfg!(target_os = "windows") && transparent {
            wgpu::InstanceDescriptor {
                backends: wgpu::Backends::DX12,
                backend_options: wgpu::BackendOptions {
                    dx12: wgpu::Dx12BackendOptions {
                        presentation_system: wgpu::Dx12SwapchainKind::DxgiFromVisual,
                        ..wgpu::Dx12BackendOptions::from_env_or_default()
                    },
                    ..wgpu::BackendOptions::from_env_or_default()
                },
                ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
            }
        } else {
            wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        };
        let instance = wgpu::Instance::new(instance_desc);
        let surface = instance
            .create_surface(window)
            .expect("failed to create wgpu surface");

        let adapter = rt
            .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                ..Default::default()
            }))
            .expect("failed to find suitable GPU adapter");

        let (device, queue) = rt
            .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .expect("failed to create wgpu device");

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let alpha_mode = if transparent {
            caps.alpha_modes
                .iter()
                .copied()
                .find(|m| *m == wgpu::CompositeAlphaMode::PreMultiplied)
                .or_else(|| {
                    caps.alpha_modes
                        .iter()
                        .copied()
                        .find(|m| *m == wgpu::CompositeAlphaMode::PostMultiplied)
                })
                .unwrap_or(caps.alpha_modes[0])
        } else {
            caps.alpha_modes
                .iter()
                .copied()
                .find(|m| *m == wgpu::CompositeAlphaMode::Opaque)
                .unwrap_or(caps.alpha_modes[0])
        };

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::default(),
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let mut egui_renderer =
            egui_wgpu::Renderer::new(&device, format, egui_wgpu::RendererOptions::default());
        let text_renderer = TermTextRenderer::new(&device, format, families, &font_search_dirs());
        egui_renderer.callback_resources.insert(text_renderer);

        Self {
            surface,
            device,
            queue,
            config,
            egui_renderer,
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    fn render_egui(
        &mut self,
        window: &Window,
        egui_ctx: &egui::Context,
        mut full_output: egui::FullOutput,
        bg: wgpu::Color,
    ) -> RenderStatus {
        let mut textures_delta = std::mem::take(&mut full_output.textures_delta);
        for (id, image_deltas) in &textures_delta.set {
            for image_delta in image_deltas {
                self.egui_renderer
                    .update_texture(&self.device, &self.queue, *id, image_delta);
            }
        }

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                for id in &textures_delta.free {
                    self.egui_renderer.free_texture(id);
                }
                textures_delta.clear();
                return RenderStatus::Reconfigure;
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                for id in &textures_delta.free {
                    self.egui_renderer.free_texture(id);
                }
                textures_delta.clear();
                return RenderStatus::Ok;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                eprintln!("wgpu surface validation error");
                for id in &textures_delta.free {
                    self.egui_renderer.free_texture(id);
                }
                textures_delta.clear();
                return RenderStatus::Ok;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: window.scale_factor() as f32,
        };

        let clipped_primitives =
            egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("conductty-frame"),
            });

        self.egui_renderer.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            &clipped_primitives,
            &screen_descriptor,
        );

        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("conductty-main-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(bg),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    occlusion_query_set: None,
                    timestamp_writes: None,
                    multiview_mask: None,
                })
                .forget_lifetime();

            self.egui_renderer
                .render(&mut pass, &clipped_primitives, &screen_descriptor);
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(frame);

        for id in &textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
        textures_delta.clear();
        RenderStatus::Ok
    }
}

struct TabNavCtx<'a> {
    manager: &'a WorkspaceManager,
    area: CoreRect,
}

impl PerformableContext for TabNavCtx<'_> {
    fn can_goto_split(&self, dir: NavDirection) -> bool {
        self.manager.active_tab().can_goto_split(dir, self.area)
    }
}

#[derive(Debug, Clone, Default)]
struct RightDrawerPane {
    plugin_idx: usize,
    snapshot: DrawerSnapshot,
    selected_idx: usize,
    scroll_to_selected: bool,
    hovered_item_idx: Option<usize>,
    input_action: Option<(String, Option<String>, String)>,
    input_buf: String,
}

fn normalize_drawer_ratios(split: usize, configured: &[f32]) -> Vec<f32> {
    let split = split.clamp(1, 3);
    if configured.len() == split && configured.iter().all(|&r| r.is_finite() && r > 0.0) {
        let sum: f32 = configured.iter().sum();
        if sum > 0.0 {
            return configured.iter().map(|r| r / sum).collect();
        }
    }
    vec![1.0 / split as f32; split]
}

fn resolve_pane_plugin_idx(
    pane_slot: usize,
    configured_panes: &[String],
    enabled_plugins: &[term_core::config::DrawerPluginConfig],
) -> usize {
    if enabled_plugins.is_empty() {
        return 0;
    }
    if let Some(target_id) = configured_panes.get(pane_slot)
        && let Some(idx) = enabled_plugins.iter().position(|p| p.id == *target_id)
    {
        return idx;
    }
    pane_slot % enabled_plugins.len()
}

fn build_right_drawer_panes(config: &AppConfig) -> (Vec<RightDrawerPane>, Vec<f32>) {
    let split = config.features.right_drawer_split.clamp(1, 3);
    let enabled: Vec<_> = config
        .plugins
        .iter()
        .filter(|p| p.enabled && !p.command.trim().is_empty())
        .cloned()
        .collect();
    let panes = (0..split)
        .map(|slot| RightDrawerPane {
            plugin_idx: resolve_pane_plugin_idx(
                slot,
                &config.features.right_drawer_panes,
                &enabled,
            ),
            ..Default::default()
        })
        .collect();
    let ratios = normalize_drawer_ratios(split, &config.features.right_drawer_ratios);
    (panes, ratios)
}

struct App {
    config: AppConfig,
    theme: ResolvedTheme,
    rt: tokio::runtime::Runtime,
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Arc<Window>>,
    gpu: Option<GpuState>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    manager: WorkspaceManager,
    panes: HashMap<PaneId, PaneRuntime>,
    mux_snapshots: HashMap<PaneId, GridSnapshot>,
    mux_last_sizes: HashMap<PaneId, (usize, usize)>,
    /// conductty-server の版が合わずつながなかったときの案内
    mux_error: Option<String>,
    next_pane_id: PaneId,
    pane_mode_active: bool,
    go_to_open: bool,
    go_to_filtering: bool,
    go_to_query: String,
    go_to_selected_idx: usize,
    /// 開いた直後・キー操作後の 1 回だけ選択行へスクロール（毎フレームだとホイール操作を奪う）
    go_to_scroll_pending: bool,
    palette_open: bool,
    palette_query: String,
    palette_selected_idx: usize,
    floating_plugin_idx: Option<usize>,
    floating_plugin_snapshot: DrawerSnapshot,
    floating_plugin_filtering: bool,
    floating_plugin_query: String,
    floating_plugin_selected_idx: usize,
    review: review::ReviewModalState,
    keybind_hints_open: bool,
    keybind_hints_scroll_offset: f32,
    keybind_hints_max_scroll: f32,
    agent_states: HashMap<PaneId, PaneAgentState>,
    agent_usage: Vec<AgentUsageQuota>,
    last_usage_fetch: Option<std::time::Instant>,
    usage_fetch_interval: std::time::Duration,
    usage_consecutive_errors: u32,
    agent_scan_start: std::time::Instant,
    last_agent_scan: std::time::Instant,
    agent_scan_deferred: bool,
    left_drawer_mode: LeftDrawerMode,
    left_drawer_selected_idx: usize,
    hovered_ws_preview: Option<(usize, Option<usize>)>,
    hovered_go_to_preview: Option<(usize, Option<usize>)>,
    floating_terminal: Option<PaneRuntime>,
    floating_terminal_open: bool,
    floating_terminal_rect: Option<CoreRect>,
    floating_terminal_terminal_rect: Option<CoreRect>,
    quick_window: Option<QuickTerminalWindow>,
    pending_open_quick_window: bool,
    review_window: Option<ReviewWindow>,
    pending_open_review_window: bool,
    double_ctrl_detector: DoubleTapDetector,
    double_alt_detector: DoubleTapDetector,
    global_hotkey_manager: Option<GlobalHotKeyManager>,
    registered_quick_hotkey: Option<HotKey>,
    global_hotkey_handler_installed: bool,
    renaming_workspace_idx: Option<usize>,
    rename_buf: String,
    rename_modal: Option<(RenameTarget, String)>,
    ui_ime_composing: bool,
    last_ui_ime_commit: Option<std::time::Instant>,
    right_drawer_open: bool,
    right_drawer_panes: Vec<RightDrawerPane>,
    right_drawer_ratios: Vec<f32>,
    focused_drawer_pane: usize,
    drawer_zoomed: bool,
    /// 非アクティブなプラグインの直近スナップショット（取得中フラグ含む）。切替時の再取得を避ける
    drawer_cache: HashMap<String, DrawerSnapshot>,
    drawer_preview_item: Option<DrawerItem>,
    cursor_pos: Pos2,
    cell_size: (f32, f32),
    mouse_sel: MouseSelection,
    wheel_pixel_acc: f64,
    wheel_line_acc: f64,
    /// 画面の下に少しだけ出す知らせ（コピー・長いコマンドの終わり）と、出した時刻
    copy_toast: Option<(String, std::time::Instant)>,
    /// アプリへマウスを報告しているときに押しているボタン（ドラッグの報告に使う）
    mouse_button_down: Option<CoreMouseButton>,
    /// 最後にマウスの動きを報告したセル。同じセルの中の動きは送らない
    mouse_last_cell: Option<(PaneId, usize, usize)>,
    /// フォーカスがあると知らせたペイン (?1004)
    focus_reported: Option<PaneId>,
    /// カーソルの点滅を数え始めた時刻。キーを打つと戻して、打っている間はカーソルを見せる
    cursor_blink_epoch: std::time::Instant,
    /// Cmd（Mac 以外は Ctrl）を押しながらマウスを重ねているリンクの URI
    hovered_link: Option<(PaneId, HoveredLink)>,
    /// ウィンドウに付けているタイトル
    window_title: String,
    /// server のペインごとに、クリップボードへ反映した OSC 52 の通し番号
    clipboard_applied: HashMap<PaneId, u64>,
    /// 押したことを PTY に送ったキー。離したことはこのキーだけ送る
    keys_sent_to_pty: std::collections::HashSet<PhysicalKey>,
    /// ペインごとに、受け取り済みのベルの回数と通知・終わったコマンドの通し番号
    pane_signals_seen: HashMap<PaneId, (u64, u64, u64)>,
    /// ベルが鳴ったが、まだ見ていないペイン（タブに 🔔 を付ける）
    bell_pending: std::collections::HashSet<PaneId>,
    /// ペインごとに最後にデスクトップの通知を出した時刻（出しすぎないため）
    last_notification_at: HashMap<Option<PaneId>, std::time::Instant>,
    /// 最後に通知音を鳴らした時刻（連続鳴動を防ぐ）
    last_sound_at: Option<std::time::Instant>,
    /// ペインごとに最後に出したエージェント通知の種類と時刻（状態が揺れても同じ通知を連発しない）
    agent_notified_at: HashMap<(PaneId, AgentNotice), std::time::Instant>,
    /// タスク完了後にまだ人間がフォーカスを当てていないペイン（フォーカスするまで DONE を維持）
    agent_unseen_done: std::collections::HashSet<PaneId>,
    clipboard: Option<arboard::Clipboard>,
    browser: Option<EmbeddedBrowser>,
    pending_browser_url: Option<String>,
    pending_browser_html: Option<String>,
    browser_error: Option<String>,
    floating_browser_mgr: FloatingBrowserManager,
    floating_browser_open: bool,
    floating_browser_url_input: String,
    floating_browser_last_url: String,
    floating_browser_url_focused: bool,
    floating_browser_request_url_focus: bool,
    floating_browser_clear_url_focus: bool,
    floating_browser_error: Option<String>,
    pending_floating_browser_loads: Vec<(u64, String)>,
    kitty_textures: HashMap<(PaneId, u32), (egui::TextureHandle, u64)>,
    router: InputRouter,
    modifiers: ModifiersState,
    suppress_next_ime_commit: bool,
    ime_preedit: Option<(String, Option<(usize, usize)>)>,
    last_terminal_area: Option<CoreRect>,
    pty_dirty: Arc<std::sync::atomic::AtomicBool>,
    window_focused: bool,
    /// CursorEntered / CursorMoved で true、CursorLeft で false
    cursor_in_window: bool,
    window_occluded: bool,
    pending_occluded_redraw: bool,
    last_redraw_at: std::time::Instant,
    pending_redraw_deadline: Option<std::time::Instant>,
    last_agent_grid_gen: HashMap<PaneId, u64>,
}

#[allow(clippy::too_many_arguments)]
fn compute_terminal_area(
    w: f32,
    h: f32,
    left_drawer_mode: LeftDrawerMode,
    right_drawer_open: bool,
    right_panel_wide: bool,
    right_toggle_enabled: bool,
    tab_count: usize,
    is_macos_non_fullscreen: bool,
    titlebar_tabs: bool,
) -> CoreRect {
    let left_w = match left_drawer_mode {
        LeftDrawerMode::Always => LEFT_DRAWER_WIDTH.min(w * 0.30),
        LeftDrawerMode::Collapsed => LEFT_RAIL_WIDTH,
        LeftDrawerMode::Hidden => 0.0,
    };

    let right_w = if right_drawer_open {
        if right_panel_wide {
            RIGHT_BROWSER_WIDTH.min(w * 0.55)
        } else {
            RIGHT_DRAWER_WIDTH.min(w * 0.45)
        }
    } else if right_toggle_enabled {
        RIGHT_RAIL_WIDTH
    } else {
        0.0
    };

    // macOS では titlebar_tabs 有効時のみタブがタイトルバー内に入る
    let top_y = if is_macos_non_fullscreen {
        MACOS_TITLEBAR_HEIGHT
            + if !titlebar_tabs && tab_count > 1 {
                TAB_BAR_HEIGHT
            } else {
                0.0
            }
    } else if tab_count > 1 {
        TAB_BAR_HEIGHT
    } else {
        0.0
    };

    CoreRect {
        x: left_w,
        y: top_y,
        width: (w - left_w - right_w).max(100.0),
        height: (h - top_y).max(80.0),
    }
}

fn quick_hit_test_cell(q: &QuickTerminalWindow, pad_x: f32, pad_y: f32) -> Option<(usize, usize)> {
    let rect = q.term_rect?;
    if q.cursor_pos.x < rect.x
        || q.cursor_pos.x > rect.x + rect.width
        || q.cursor_pos.y < rect.y
        || q.cursor_pos.y > rect.y + rect.height
    {
        return None;
    }
    let (char_w, row_h) = q.cell_size;
    let col = ((q.cursor_pos.x - rect.x - pad_x).max(0.0) / char_w).floor() as usize;
    let row = ((q.cursor_pos.y - rect.y - pad_y).max(0.0) / row_h).floor() as usize;
    Some((col, row))
}

fn update_quick_hovered_link(q: &mut QuickTerminalWindow, pad_x: f32, pad_y: f32) {
    let hovered = is_link_modifier_held(cfg!(target_os = "macos"), q.modifiers)
        .then(|| quick_hit_test_cell(q, pad_x, pad_y))
        .flatten()
        .and_then(|(col, row)| q.runtime.grid.lock().ok().and_then(|g| g.link_at(col, row)));
    if hovered == q.hovered_link {
        return;
    }
    q.window.set_cursor(if hovered.is_some() {
        winit::window::CursorIcon::Pointer
    } else {
        winit::window::CursorIcon::Default
    });
    q.window.request_redraw();
    q.hovered_link = hovered;
}

impl App {
    fn terminal_area(&self) -> CoreRect {
        if let Some(area) = self.last_terminal_area {
            return area;
        }
        let (w, h) = if let Some(window) = &self.window {
            let size = window.inner_size();
            let scale = window.scale_factor() as f32;
            (
                (size.width as f32 / scale).max(100.0),
                (size.height as f32 / scale).max(100.0),
            )
        } else {
            (1200.0, 800.0)
        };

        let right_panel_wide = self.browser.is_some() || self.drawer_preview_item.is_some();
        let right_toggle_enabled =
            self.config.features.right_drawer && self.config.features.right_drawer_toggle_button;
        let is_macos_non_fullscreen = cfg!(target_os = "macos")
            && self
                .window
                .as_ref()
                .is_none_or(|win| win.fullscreen().is_none());

        compute_terminal_area(
            w,
            h,
            self.left_drawer_mode,
            self.right_drawer_open,
            right_panel_wide,
            right_toggle_enabled,
            self.manager.active_workspace().tabs.len(),
            is_macos_non_fullscreen,
            self.config.features.titlebar_tabs,
        )
    }

    fn grid_size_for_rect(&self, rect: CoreRect) -> (usize, usize) {
        let (char_w, row_h) = self.cell_size;
        let pad_x = self.config.appearance.window_padding_x;
        let pad_y = self.config.appearance.window_padding_y;
        let cols = ((rect.width - pad_x * 2.0) / char_w.max(1.0))
            .floor()
            .max(10.0) as usize;
        let rows = ((rect.height - pad_y * 2.0) / row_h.max(1.0))
            .floor()
            .max(4.0) as usize;
        (cols, rows)
    }

    fn expected_pane_grid_size(&self, split: Option<SplitDirection>) -> (usize, usize) {
        let area = self.terminal_area();
        if let Some(dir) = split {
            let focused = self.manager.active_tab().focused_pane;
            let base_rect = self
                .manager
                .active_tab()
                .visible_rects(area)
                .into_iter()
                .find(|(pid, _)| *pid == focused)
                .map(|(_, r)| r)
                .unwrap_or(area);
            let split_rect = match dir {
                SplitDirection::Horizontal => CoreRect {
                    width: base_rect.width * 0.5,
                    ..base_rect
                },
                SplitDirection::Vertical => CoreRect {
                    height: base_rect.height * 0.5,
                    ..base_rect
                },
            };
            self.grid_size_for_rect(split_rect)
        } else {
            self.grid_size_for_rect(area)
        }
    }

    fn sync_visible_pane_sizes(&mut self) {
        if self.config.features.multiplexer_mode {
            return;
        }
        let area = self.terminal_area();
        let visible = self.manager.active_tab().visible_rects(area);
        let sizes: Vec<(PaneId, (usize, usize))> = visible
            .into_iter()
            .map(|(pid, rect)| (pid, self.grid_size_for_rect(rect)))
            .collect();
        for (pid, (cols, rows)) in sizes {
            if let Some(runtime) = self.panes.get_mut(&pid)
                && runtime.last_size != (cols, rows)
            {
                runtime.last_size = (cols, rows);
                if let Ok(mut g) = runtime.grid.lock() {
                    g.resize(cols, rows);
                }
                let _ = runtime.pty.resize(cols as u16, rows as u16);
            }
        }
    }

    fn spawn_pty_runtime(
        &self,
        id: PaneId,
        cols: usize,
        rows: usize,
        cwd: Option<&str>,
    ) -> Option<PaneRuntime> {
        match PtySession::spawn(
            cols as u16,
            rows as u16,
            &self.config.shell.windows_default_prog,
            cwd.map(std::path::Path::new),
            self.config.shell.shell_integration,
            // `conductty agent-report` が報告先のペインと、この GUI の IPC 接続先を知るため
            &[
                ("CONDUCTTY_PANE_ID", id.to_string()),
                ("CONDUCTTY_IPC_ADDR", ipc_addr()),
            ],
        ) {
            Ok(mut pty) => {
                let (_, dummy_rx) = std::sync::mpsc::channel();
                let rx = std::mem::replace(&mut pty.output_rx, dummy_rx);
                let (_, dummy_exit_rx) = std::sync::mpsc::channel();
                let exit_rx = std::mem::replace(&mut pty.exit_rx, dummy_exit_rx);

                let mut grid = TerminalGrid::new(cols, rows);
                grid.set_theme(&self.theme);
                grid.shell_pid = pty.pid();
                let grid = Arc::new(Mutex::new(grid));
                let grid_clone = Arc::clone(&grid);
                let proxy_out = self.proxy.clone();
                let pty_dirty = Arc::clone(&self.pty_dirty);
                thread::spawn(move || {
                    while let Ok(bytes) = rx.recv() {
                        let mut sync_active = false;
                        if let Ok(mut g) = grid_clone.lock() {
                            g.feed_bytes(&bytes);
                            sync_active = g.synchronized_output;
                        }
                        if !sync_active
                            && !pty_dirty.swap(true, std::sync::atomic::Ordering::AcqRel)
                        {
                            let _ = proxy_out.send_event(UserEvent::PtyOutput);
                        }
                    }
                });

                let proxy_exit = self.proxy.clone();
                thread::spawn(move || {
                    if exit_rx.recv().is_ok() {
                        let _ = proxy_exit.send_event(UserEvent::PaneExited(id));
                    }
                });
                Some(PaneRuntime {
                    pty,
                    grid,
                    last_size: (cols, rows),
                })
            }
            Err(err) => {
                eprintln!("PTY spawn error: {err}");
                None
            }
        }
    }

    fn spawn_pane(&mut self) -> Option<PaneId> {
        self.spawn_pane_for_split(None)
    }

    fn spawn_pane_for_split(&mut self, split: Option<SplitDirection>) -> Option<PaneId> {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        let (cols, rows) = self.expected_pane_grid_size(split);
        // Ghostty と同じく、フォーカス中のペインのカレントディレクトリ (OSC 7) で新しいペインを開く
        let (_, cwd) = self.pane_title_and_cwd(self.manager.active_tab().focused_pane);
        let runtime = self.spawn_pty_runtime(id, cols, rows, cwd.as_deref())?;
        self.panes.insert(id, runtime);
        Some(id)
    }

    fn active_target_pane(&self) -> PaneId {
        if self.floating_terminal_open && self.floating_terminal.is_some() {
            FLOATING_PANE_ID
        } else {
            self.manager.active_tab().focused_pane
        }
    }

    fn overlay_runtime(&self, pane_id: PaneId) -> Option<&PaneRuntime> {
        if pane_id == FLOATING_PANE_ID {
            self.floating_terminal.as_ref()
        } else {
            None
        }
    }

    fn overlay_runtime_mut(&mut self, pane_id: PaneId) -> Option<&mut PaneRuntime> {
        if pane_id == FLOATING_PANE_ID {
            self.floating_terminal.as_mut()
        } else {
            None
        }
    }

    fn clear_pane_interaction_state(&mut self, pane_id: PaneId) {
        if self
            .mouse_sel
            .selection
            .is_some_and(|(pid, _, _)| pid == pane_id)
        {
            self.mouse_sel = MouseSelection::default();
        }
        if self
            .mouse_last_cell
            .is_some_and(|(pid, _, _)| pid == pane_id)
        {
            self.mouse_last_cell = None;
        }
    }

    fn close_floating_terminal(&mut self) {
        if self.floating_terminal_open {
            self.floating_terminal_open = false;
            self.floating_terminal_rect = None;
            self.floating_terminal_terminal_rect = None;
            self.clear_pane_interaction_state(FLOATING_PANE_ID);
        }
    }

    fn close_quick_terminal(&mut self) {
        self.quick_window = None;
        self.pending_open_quick_window = false;
    }

    fn close_review_window(&mut self) {
        self.review_window = None;
        self.pending_open_review_window = false;
        self.review.open = false;
        if let Some(window) = &self.window {
            focus_window_if_allowed(window);
            window.request_redraw();
        }
    }

    fn create_review_window(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(rw) = &self.review_window {
            focus_window_if_allowed(&rw.window);
            rw.window.request_redraw();
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title("Conductty Code Review")
            .with_inner_size(winit::dpi::LogicalSize::new(1180.0, 780.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(720.0, 480.0));
        let Ok(window) = event_loop.create_window(attrs) else {
            return;
        };
        let window = Arc::new(window);
        let egui_ctx = egui::Context::default();
        configure_fonts(&egui_ctx, &self.config.appearance.font_families);
        apply_theme_visuals(&egui_ctx, &self.theme);
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        let gpu = GpuState::new(
            window.clone(),
            &self.rt,
            false,
            &self.config.appearance.font_families,
        );
        window.set_ime_allowed(true);
        focus_window_if_allowed(&window);
        window.request_redraw();
        self.review.open = true;
        self.review_window = Some(ReviewWindow {
            window,
            gpu,
            egui_ctx,
            egui_state,
        });
    }

    fn apply_review_ui_action(&mut self, action: review::ReviewUiAction) -> bool {
        match action {
            review::ReviewUiAction::None => false,
            review::ReviewUiAction::CompleteReview => {
                if let Some(rf) = &self.review.review_file
                    && let Err(err) = review::save_review_state(rf, &self.review.state)
                {
                    self.review.error = Some(err);
                }
                self.close_review_window();
                false
            }
            review::ReviewUiAction::Lgtm => {
                self.review.state.status = review::ReviewStatus::Lgtm;
                for t in &mut self.review.state.threads {
                    t.resolved = true;
                }
                if let Some(rf) = &self.review.review_file
                    && let Err(err) = review::save_review_state(rf, &self.review.state)
                {
                    self.review.error = Some(err);
                }
                self.close_review_window();
                false
            }
            review::ReviewUiAction::Refresh => {
                self.trigger_review_refresh();
                true
            }
            review::ReviewUiAction::ToggleScope => {
                self.review.scope = match self.review.scope {
                    review::DiffScope::WorkingTree => review::DiffScope::LastCommit,
                    review::DiffScope::LastCommit => review::DiffScope::WorkingTree,
                };
                self.trigger_review_refresh();
                true
            }
            review::ReviewUiAction::SubmitToAi => {
                self.submit_review_to_ai();
                true
            }
            review::ReviewUiAction::ClearAll => {
                self.review.state.threads.clear();
                self.review.state.status = review::ReviewStatus::Open;
                self.review.state.last_error = None;
                if let Some(rf) = &self.review.review_file {
                    let _ = review::save_review_state(rf, &self.review.state);
                }
                true
            }
            review::ReviewUiAction::SaveState => {
                if let Some(rf) = &self.review.review_file
                    && let Err(err) = review::save_review_state(rf, &self.review.state)
                {
                    self.review.error = Some(err);
                }
                true
            }
        }
    }

    fn handle_review_window_event(&mut self, event: WindowEvent) {
        let Some(mut rw) = self.review_window.take() else {
            return;
        };

        let mut close_now = false;
        let mut need_redraw = false;

        let is_typing =
            self.review.draft_target.is_some() || rw.egui_ctx.egui_wants_keyboard_input();
        if !is_typing
            && let WindowEvent::KeyboardInput {
                event: ref key_ev, ..
            } = event
            && key_ev.state == ElementState::Pressed
        {
            let handled = match &key_ev.logical_key {
                Key::Named(NamedKey::ArrowDown) => {
                    if self.review.total_nav_rows > 0 {
                        self.review.cursor_idx =
                            (self.review.cursor_idx + 1).min(self.review.total_nav_rows - 1);
                        self.review.scroll_to_cursor = true;
                    }
                    true
                }
                Key::Named(NamedKey::ArrowUp) => {
                    self.review.cursor_idx = self.review.cursor_idx.saturating_sub(1);
                    self.review.scroll_to_cursor = true;
                    true
                }
                Key::Character(s) => match s.as_str() {
                    "j" => {
                        if self.review.total_nav_rows > 0 {
                            self.review.cursor_idx =
                                (self.review.cursor_idx + 1).min(self.review.total_nav_rows - 1);
                            self.review.scroll_to_cursor = true;
                        }
                        true
                    }
                    "k" => {
                        self.review.cursor_idx = self.review.cursor_idx.saturating_sub(1);
                        self.review.scroll_to_cursor = true;
                        true
                    }
                    "g" => {
                        self.review.cursor_idx = 0;
                        self.review.scroll_to_cursor = true;
                        true
                    }
                    "G" => {
                        if self.review.total_nav_rows > 0 {
                            self.review.cursor_idx = self.review.total_nav_rows - 1;
                            self.review.scroll_to_cursor = true;
                        }
                        true
                    }
                    "c" => {
                        if let Some(target) = self.review.cursor_target.clone() {
                            self.review.draft_target = Some(target);
                            self.review.draft_buf.clear();
                            self.review.focus_draft_next_frame = true;
                        }
                        true
                    }
                    "v" => {
                        self.review.view_mode = match self.review.view_mode {
                            review::DiffViewMode::Unified => review::DiffViewMode::Split,
                            review::DiffViewMode::Split => review::DiffViewMode::Unified,
                        };
                        true
                    }
                    "r" => {
                        self.trigger_review_refresh();
                        true
                    }
                    _ => false,
                },
                _ => false,
            };
            if handled {
                rw.window.request_redraw();
                self.review_window = Some(rw);
                return;
            }
        }

        let response = rw.egui_state.on_window_event(&rw.window, &event);
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            rw.window.request_redraw();
        }

        match event {
            WindowEvent::CloseRequested => {
                close_now = true;
            }
            WindowEvent::Resized(size) => {
                rw.gpu.resize(size.width, size.height);
                rw.window.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && matches!(event.logical_key, Key::Named(NamedKey::Escape)) =>
            {
                if self.review.draft_target.is_some() {
                    self.review.draft_target = None;
                    self.review.draft_buf.clear();
                    need_redraw = true;
                }
            }
            WindowEvent::RedrawRequested => {
                let raw_input = rw.egui_state.take_egui_input(&rw.window);
                let theme = self.theme;
                let pal = UiPalette::new(&theme);
                let mut review_modal = std::mem::take(&mut self.review);
                let mut review_action = review::ReviewUiAction::None;

                let mut full_output = rw.egui_ctx.run_ui(raw_input, |ui| {
                    review_action = review::render_review_panel(
                        ui,
                        panel_color(theme.drawer_bg, 1.0),
                        pal.accent,
                        pal.fg,
                        pal.muted,
                        pal.dim,
                        pal.card_active,
                        &mut review_modal,
                    );
                });

                self.review = review_modal;
                let platform_output = std::mem::take(&mut full_output.platform_output);
                rw.egui_state
                    .handle_platform_output(&rw.window, platform_output);

                let bg = bg_from_rgb(theme.bg, 1.0);
                match rw
                    .gpu
                    .render_egui(&rw.window, &rw.egui_ctx, full_output, bg)
                {
                    RenderStatus::Ok => {}
                    RenderStatus::Reconfigure => {
                        let size = rw.window.inner_size();
                        rw.gpu.resize(size.width, size.height);
                    }
                }

                need_redraw = self.apply_review_ui_action(review_action);
                if self.review_window.is_none() && !self.review.open {
                    close_now = true;
                }
            }
            _ => {}
        }

        if close_now {
            self.review_window = None;
            self.review.open = false;
            if let Some(window) = &self.window {
                focus_window_if_allowed(window);
                window.request_redraw();
            }
        } else {
            if need_redraw {
                rw.window.request_redraw();
            }
            self.review_window = Some(rw);
        }
    }

    fn create_quick_terminal_window(&mut self, event_loop: &ActiveEventLoop) {
        self.close_quick_terminal();
        let monitor = self
            .window
            .as_ref()
            .and_then(|w| w.current_monitor())
            .or_else(|| event_loop.primary_monitor());
        let (mon_x, mon_y, mon_w, mon_h) = monitor
            .map(|m| {
                let scale = m.scale_factor();
                let pos = m.position().to_logical::<f64>(scale);
                let size = m.size().to_logical::<f64>(scale);
                (pos.x, pos.y, size.width, size.height)
            })
            .unwrap_or((0.0, 0.0, 1440.0, 900.0));
        let (win_x, win_y, win_w, win_h) = quick_terminal_window_bounds(
            mon_x,
            mon_y,
            mon_w,
            mon_h,
            self.config.features.quick_terminal_position,
        );

        let transparent = self.config.appearance.background_opacity < 1.0;
        let attrs = WindowAttributes::default()
            .with_title("conductty quick terminal")
            .with_inner_size(winit::dpi::LogicalSize::new(win_w, win_h))
            .with_position(winit::dpi::LogicalPosition::new(win_x, win_y))
            .with_decorations(false)
            .with_transparent(transparent)
            .with_window_level(WindowLevel::AlwaysOnTop);

        let Ok(window) = event_loop.create_window(attrs) else {
            return;
        };
        let window = Arc::new(window);
        win_backdrop::apply(&window, self.config.appearance.background_opacity);

        let egui_ctx = egui::Context::default();
        configure_fonts(&egui_ctx, &self.config.appearance.font_families);
        apply_theme_visuals(&egui_ctx, &self.theme);
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        let gpu = GpuState::new(
            window.clone(),
            &self.rt,
            transparent,
            &self.config.appearance.font_families,
        );
        window.set_ime_allowed(true);

        let cols = ((win_w as f32 - self.config.appearance.window_padding_x * 2.0) / 10.0)
            .floor()
            .max(20.0) as usize;
        let rows = ((win_h as f32 - 36.0 - self.config.appearance.window_padding_y * 2.0) / 22.0)
            .floor()
            .max(6.0) as usize;
        let (_, cwd) = self.pane_title_and_cwd(self.manager.active_tab().focused_pane);
        let Some(runtime) = self.spawn_pty_runtime(QUICK_PANE_ID, cols, rows, cwd.as_deref())
        else {
            return;
        };

        window.set_outer_position(winit::dpi::LogicalPosition::new(win_x, win_y));
        focus_window_if_allowed(&window);
        window.request_redraw();
        self.quick_window = Some(QuickTerminalWindow {
            window,
            gpu,
            egui_ctx,
            egui_state,
            runtime,
            has_focused: false,
            modifiers: ModifiersState::empty(),
            cursor_pos: Pos2::ZERO,
            cell_size: self.cell_size,
            term_rect: None,
            selection: None,
            selecting: false,
            hovered_link: None,
            ime_preedit: None,
            keys_sent_to_pty: std::collections::HashSet::new(),
            wheel_pixel_acc: 0.0,
            wheel_line_acc: 0.0,
        });
    }

    fn open_floating_terminal(&mut self) {
        if self.floating_terminal.is_none() {
            let (cols, rows) = self.expected_pane_grid_size(None);
            let (_, cwd) = self.pane_title_and_cwd(self.manager.active_tab().focused_pane);
            self.floating_terminal =
                self.spawn_pty_runtime(FLOATING_PANE_ID, cols, rows, cwd.as_deref());
        }
        if self.floating_terminal.is_some() {
            self.floating_terminal_open = true;
            self.go_to_open = false;
            self.keybind_hints_open = false;
            self.rename_modal = None;
            self.router.mode = InputMode::Normal;
        }
    }

    fn toggle_floating_terminal(&mut self) {
        if self.config.keybinds.floating_terminal.trim().is_empty() {
            return;
        }
        if self.floating_terminal_open {
            self.close_floating_terminal();
            return;
        }
        self.open_floating_terminal();
    }

    fn sync_quick_terminal_hotkey(&mut self) {
        if !self.global_hotkey_handler_installed {
            let proxy = self.proxy.clone();
            GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
                if event.state == HotKeyState::Pressed {
                    let _ = proxy.send_event(UserEvent::GlobalHotKey(event.id()));
                }
            }));
            self.global_hotkey_handler_installed = true;
        }
        let next = parse_global_hotkey(&self.config.keybinds.quick_terminal);
        if next == self.registered_quick_hotkey {
            return;
        }
        if self.global_hotkey_manager.is_none() && next.is_some() {
            match GlobalHotKeyManager::new() {
                Ok(mgr) => self.global_hotkey_manager = Some(mgr),
                Err(err) => eprintln!("[conductty] global hotkey manager init failed: {err}"),
            }
        }
        if let Some(mgr) = &self.global_hotkey_manager {
            if let Some(old) = self.registered_quick_hotkey.take() {
                let _ = mgr.unregister(old);
            }
            if let Some(hk) = next {
                if let Err(err) = mgr.register(hk) {
                    eprintln!("[conductty] failed to register quick_terminal hotkey: {err}");
                } else {
                    self.registered_quick_hotkey = Some(hk);
                }
            }
        }
    }

    fn start_ipc_server(&self) {
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            use std::sync::Arc;
            use std::time::Duration;
            use tokio::io::{AsyncWriteExt, BufReader};
            use tokio::net::TcpListener;

            let Ok(ipc_token) = read_or_create_ipc_token() else {
                return;
            };
            let ipc_token = Arc::new(ipc_token);
            let bind_addr = ipc_addr();
            let Ok(listener) = TcpListener::bind(&bind_addr).await else {
                return;
            };
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let proxy = proxy.clone();
                let ipc_token = Arc::clone(&ipc_token);
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut buf_reader = BufReader::new(reader);
                    loop {
                        let read_res = tokio::time::timeout(
                            Duration::from_secs(30),
                            read_bounded_line(&mut buf_reader, MAX_IPC_REQUEST_BYTES),
                        )
                        .await;
                        let line = match read_res {
                            Ok(Ok(Some(line))) => line,
                            Ok(Ok(None)) => break,
                            Ok(Err(e)) => {
                                if let Ok(mut json) =
                                    serde_json::to_string(&MuxResponse::Error { message: e })
                                {
                                    json.push('\n');
                                    let _ = writer.write_all(json.as_bytes()).await;
                                }
                                break;
                            }
                            Err(_) => break,
                        };
                        let (resp, should_close) =
                            match parse_authenticated_request(&line, &ipc_token) {
                                Ok(req) => {
                                    let (tx, rx) = tokio::sync::oneshot::channel();
                                    let r = if proxy
                                        .send_event(UserEvent::IpcRequest(req, tx))
                                        .is_err()
                                    {
                                        MuxResponse::Error {
                                            message: "GUI event loop closed".to_string(),
                                        }
                                    } else {
                                        tokio::time::timeout(Duration::from_secs(5), rx)
                                            .await
                                            .ok()
                                            .and_then(|res| res.ok())
                                            .unwrap_or(MuxResponse::Error {
                                                message: "IPC timeout".to_string(),
                                            })
                                    };
                                    (r, false)
                                }
                                Err(e) => (MuxResponse::Error { message: e }, true),
                            };
                        if let Ok(mut json) = serde_json::to_string(&resp) {
                            json.push('\n');
                            if writer.write_all(json.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                        if should_close {
                            break;
                        }
                    }
                });
            }
        });
    }

    fn handle_ipc_request(&mut self, req: MuxRequest) -> MuxResponse {
        match req {
            MuxRequest::Ping => MuxResponse::Pong,
            MuxRequest::ListPanes => {
                let focused = self.manager.active_tab().focused_pane;
                let mut panes = Vec::new();
                for ws in &self.manager.workspaces {
                    for (t_idx, tab) in ws.tabs.iter().enumerate() {
                        for pid in tab.all_panes() {
                            panes.push(PaneInfo {
                                pane_id: pid,
                                workspace: ws.name.clone(),
                                tab_index: t_idx + 1,
                                focused: pid == focused,
                                name: self.manager.pane_name(pid).map(str::to_string),
                            });
                        }
                    }
                }
                MuxResponse::Panes { panes }
            }
            MuxRequest::ListSpaces => {
                let active_ws = self.manager.active_workspace;
                let spaces = self
                    .manager
                    .workspaces
                    .iter()
                    .enumerate()
                    .map(|(index, ws)| SpaceInfo {
                        index,
                        name: ws.name.clone(),
                        tabs: ws.tabs.len(),
                        panes: ws.pane_count(),
                        active: index == active_ws,
                    })
                    .collect();
                MuxResponse::Spaces { spaces }
            }
            MuxRequest::ListAgents => {
                self.refresh_agent_states_inner(true);
                let mut agents = Vec::new();
                for ws in &self.manager.workspaces {
                    for (t_idx, tab) in ws.tabs.iter().enumerate() {
                        for pid in tab.all_panes() {
                            if let Some(st) = self.agent_states.get(&pid) {
                                agents.push(AgentInfo {
                                    pane_id: pid,
                                    workspace: ws.name.clone(),
                                    tab_index: t_idx + 1,
                                    kind: st.kind.label().to_string(),
                                    status: st.status.badge().to_string(),
                                    summary: st.summary.clone(),
                                });
                            }
                        }
                    }
                }
                MuxResponse::Agents { agents }
            }
            MuxRequest::CapturePane { pane_id } => {
                if let Some(pane) = self.panes.get(&pane_id)
                    && let Ok(g) = pane.grid.lock()
                {
                    let (lines, _) = snapshot_visible_lines(&g.snapshot());
                    return MuxResponse::Captured {
                        pane_id,
                        text: lines.join("\n"),
                    };
                }
                MuxResponse::Error {
                    message: format!("pane {pane_id} not found"),
                }
            }
            MuxRequest::SpawnPane { kind } => {
                let split_dir = split_dir_for_spawn(kind);
                let Some(new_id) = self.spawn_pane_for_split(split_dir) else {
                    return MuxResponse::Error {
                        message: "failed to spawn pane".to_string(),
                    };
                };
                match kind {
                    SpawnKind::SplitRight | SpawnKind::SplitDown => {
                        if let Some(dir) = split_dir {
                            self.manager.active_tab_mut().split_focused(new_id, dir);
                            self.sync_visible_pane_sizes();
                        }
                    }
                    SpawnKind::NewTab => {
                        self.manager.add_tab(new_id);
                    }
                    SpawnKind::NewWorkspace => {
                        let num = self.manager.workspaces.len();
                        self.manager.add_workspace(format!("Dev {num}"), new_id);
                    }
                }
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::FocusPane { pane_id } => {
                for (ws_idx, ws) in self.manager.workspaces.iter().enumerate() {
                    for (tab_idx, tab) in ws.tabs.iter().enumerate() {
                        if tab.all_panes().contains(&pane_id) {
                            self.manager.switch_workspace(ws_idx);
                            self.manager.switch_tab(tab_idx);
                            self.manager.active_tab_mut().focused_pane = pane_id;
                            self.left_drawer_selected_idx = ws_idx;
                            return MuxResponse::Ok { delivered_to: 1 };
                        }
                    }
                }
                MuxResponse::Error {
                    message: format!("pane {pane_id} not found"),
                }
            }
            MuxRequest::ClosePane { pane_id } => {
                if !self.panes.contains_key(&pane_id) {
                    return MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    };
                }
                if self.panes.len() <= 1 {
                    return MuxResponse::Error {
                        message: "cannot close the last pane".to_string(),
                    };
                }
                self.cleanup_closed_pane(pane_id);
                self.manager.close_pane(pane_id);
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::CloseWorkspace { idx } => {
                if idx == 0 {
                    return MuxResponse::Error {
                        message: "cannot close Master Space".to_string(),
                    };
                }
                if idx >= self.manager.workspaces.len() {
                    return MuxResponse::Error {
                        message: format!("space {idx} not found"),
                    };
                }
                let closed = self.manager.close_workspace(idx);
                for pid in closed {
                    self.cleanup_closed_pane(pid);
                }
                if self.left_drawer_selected_idx >= self.manager.workspaces.len() {
                    self.left_drawer_selected_idx = self.manager.workspaces.len() - 1;
                }
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::RenameWorkspace { idx, name } => {
                self.manager.rename_workspace(idx, name);
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::RenameTab {
                ws_idx,
                tab_idx,
                name,
            } => {
                self.manager.rename_tab(ws_idx, tab_idx, name);
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::RenamePane { pane_id, name } => {
                self.manager.rename_pane(pane_id, name);
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::ToggleZoom => {
                self.manager.active_tab_mut().toggle_zoom();
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::SendKeys {
                pane_id,
                text,
                broadcast,
            } => {
                let mut delivered = 0;
                if broadcast {
                    for pane in self.panes.values_mut() {
                        if pane.pty.write_bytes(text.as_bytes()).is_ok() {
                            delivered += 1;
                        }
                    }
                } else {
                    let target = pane_id.unwrap_or_else(|| self.manager.active_tab().focused_pane);
                    if let Some(pane) = self.panes.get_mut(&target) {
                        if pane.pty.write_bytes(text.as_bytes()).is_ok() {
                            delivered = 1;
                        }
                    } else {
                        return MuxResponse::Error {
                            message: format!("pane {target} not found"),
                        };
                    }
                }
                MuxResponse::Ok {
                    delivered_to: delivered,
                }
            }
            MuxRequest::AgentReport { pane_id, state } => {
                let Some(pane) = self.panes.get(&pane_id) else {
                    return MuxResponse::Error {
                        message: format!("pane {pane_id} not found"),
                    };
                };
                if let Ok(mut g) = pane.grid.lock() {
                    g.set_agent_status(state);
                }
                self.refresh_agent_states_inner(true);
                MuxResponse::Ok { delivered_to: 1 }
            }
            MuxRequest::SetTheme { theme } => {
                let Some((name, _)) = find_theme(&theme) else {
                    return MuxResponse::Error {
                        message: format!("unknown theme: {theme}"),
                    };
                };
                self.config.appearance.theme = name;
                // [theme] の個別上書き色も維持するため resolve_theme() 経由で再計算する
                self.theme = self.config.resolve_theme();
                apply_theme_visuals(&self.egui_ctx, &self.theme);
                self.apply_theme_to_grids();
                MuxResponse::Ok { delivered_to: 1 }
            }
            _ => MuxResponse::Error {
                message: "supported in conductty-server (--mux) mode only".to_string(),
            },
        }
    }

    fn enabled_plugins(&self) -> Vec<term_core::config::DrawerPluginConfig> {
        self.config
            .plugins
            .iter()
            .filter(|p| {
                p.enabled
                    && p.surface == term_core::config::PluginSurface::Drawer
                    && !p.command.trim().is_empty()
            })
            .cloned()
            .collect()
    }

    fn build_floating_plugin_config_json(
        &mut self,
        plugin: &term_core::config::DrawerPluginConfig,
    ) -> serde_json::Value {
        self.refresh_agent_states_inner(true);
        let mut cfg =
            serde_json::to_value(&plugin.config).unwrap_or_else(|_| serde_json::json!({}));
        if !cfg.is_object() {
            cfg = serde_json::json!({});
        }
        let active_ws_idx = self.manager.active_workspace;
        let mut sessions = Vec::new();
        for (ws_idx, ws) in self.manager.workspaces.iter().enumerate() {
            for (tab_idx, tab) in ws.tabs.iter().enumerate() {
                for pane_id in tab.all_panes() {
                    if let Some(st) = self.agent_states.get(&pane_id) {
                        let is_focused = ws_idx == active_ws_idx
                            && tab_idx == ws.active_tab
                            && pane_id == tab.focused_pane;
                        sessions.push(serde_json::json!({
                            "pane_id": pane_id,
                            "ws_idx": ws_idx,
                            "ws_name": ws.name,
                            "tab_idx": tab_idx,
                            "tab_name": tab.name,
                            "pane_name": self.manager.pane_name(pane_id),
                            "agent": st.kind.label(),
                            "status": st.status.badge(),
                            "summary": st.summary,
                            "is_focused": is_focused,
                        }));
                    }
                }
            }
        }
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert(
                "_conductty_sessions".to_string(),
                serde_json::Value::Array(sessions),
            );
        }
        cfg
    }

    fn trigger_floating_plugin_fetch(&mut self, plugin_idx: usize) {
        let Some(plugin) = self.config.plugins.get(plugin_idx).cloned() else {
            return;
        };
        self.floating_plugin_snapshot.plugin_id = plugin.id.clone();
        self.floating_plugin_snapshot.title = plugin.name.clone();
        self.floating_plugin_snapshot.is_loading = true;
        self.floating_plugin_snapshot.last_error = None;
        let cfg_json = self.build_floating_plugin_config_json(&plugin);
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            let snapshot = fetch_plugin_snapshot(
                &plugin.id,
                &plugin.name,
                &plugin.command,
                &plugin.args,
                cfg_json,
            )
            .await;
            let _ = proxy.send_event(UserEvent::FloatingPluginUpdated(plugin_idx, snapshot));
        });
    }

    fn trigger_floating_plugin_action(
        &mut self,
        plugin_idx: usize,
        action_id: String,
        item_id: Option<String>,
    ) {
        let Some(plugin) = self.config.plugins.get(plugin_idx).cloned() else {
            return;
        };
        self.floating_plugin_snapshot.is_loading = true;
        let cfg_json = self.build_floating_plugin_config_json(&plugin);
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            let snapshot = invoke_plugin_action(
                &plugin.id,
                &plugin.name,
                &plugin.command,
                &plugin.args,
                &action_id,
                item_id,
                None,
                cfg_json,
            )
            .await;
            let _ = proxy.send_event(UserEvent::FloatingPluginUpdated(plugin_idx, snapshot));
        });
    }

    fn apply_drawer_effects(&mut self, effects: Vec<DrawerEffect>) {
        for eff in effects {
            match eff {
                DrawerEffect::OpenUrl { url } => open_url(&url),
                DrawerEffect::PreviewUrl { url } => {
                    self.open_url_by_config(url);
                }
                DrawerEffect::SendToPane { text } => {
                    self.send_text_to_focused_pane(&text);
                }
                DrawerEffect::CopyToClipboard { text } => {
                    if let Some(cb) = &mut self.clipboard {
                        let _ = cb.set_text(text);
                    }
                }
                DrawerEffect::FocusPane { pane_id } => {
                    let target_pid = pane_id as PaneId;
                    let mut found: Option<(usize, usize)> = None;
                    for (ws_idx, ws) in self.manager.workspaces.iter().enumerate() {
                        for (tab_idx, tab) in ws.tabs.iter().enumerate() {
                            if tab.all_panes().contains(&target_pid) {
                                found = Some((ws_idx, tab_idx));
                                break;
                            }
                        }
                        if found.is_some() {
                            break;
                        }
                    }
                    if let Some((ws_idx, tab_idx)) = found {
                        self.jump_to_pane(ws_idx, tab_idx, target_pid);
                    }
                    self.floating_plugin_idx = None;
                    self.floating_plugin_filtering = false;
                    self.floating_plugin_query.clear();
                    self.floating_plugin_selected_idx = 0;
                }
            }
        }
    }

    fn activate_floating_plugin_item(&mut self, plugin_idx: usize, item: DrawerItem) {
        if let Some(first_act) = item.actions.first() {
            self.trigger_floating_plugin_action(plugin_idx, first_act.id.clone(), Some(item.id));
        } else if !item.url.is_empty() {
            open_url(&item.url);
            self.floating_plugin_idx = None;
        } else if let Some(send) = &item.send_text
            && !send.trim().is_empty()
        {
            self.send_text_to_focused_pane(send);
            self.floating_plugin_idx = None;
        }
    }

    fn focused_drawer_pane(&self) -> &RightDrawerPane {
        let idx = self
            .focused_drawer_pane
            .min(self.right_drawer_panes.len().saturating_sub(1));
        &self.right_drawer_panes[idx]
    }

    fn focused_drawer_pane_mut(&mut self) -> &mut RightDrawerPane {
        let idx = self
            .focused_drawer_pane
            .min(self.right_drawer_panes.len().saturating_sub(1));
        self.focused_drawer_pane = idx;
        &mut self.right_drawer_panes[idx]
    }

    fn trigger_drawer_refresh_pane(&mut self, pane_idx: usize) {
        let plugins = self.enabled_plugins();
        let Some(pane) = self.right_drawer_panes.get_mut(pane_idx) else {
            return;
        };
        if plugins.is_empty() {
            pane.snapshot = DrawerSnapshot {
                plugin_id: String::new(),
                title: "Drawer".to_string(),
                sections: Vec::new(),
                is_loading: false,
                last_error: None,
                ..Default::default()
            };
            return;
        }
        if pane.plugin_idx >= plugins.len() {
            pane.plugin_idx = 0;
        }
        let plugin = plugins[pane.plugin_idx].clone();
        if pane.snapshot.plugin_id == plugin.id && pane.snapshot.is_loading {
            return;
        }
        pane.snapshot.plugin_id = plugin.id.clone();
        pane.snapshot.title = plugin.name.clone();
        pane.snapshot.is_loading = true;
        let proxy = self.proxy.clone();
        let cfg_json = serde_json::to_value(&plugin.config).unwrap_or(serde_json::Value::Null);
        self.rt.spawn(async move {
            let snapshot = fetch_plugin_snapshot(
                &plugin.id,
                &plugin.name,
                &plugin.command,
                &plugin.args,
                cfg_json,
            )
            .await;
            let _ = proxy.send_event(UserEvent::DrawerUpdated(snapshot));
        });
    }

    fn trigger_drawer_refresh_all(&mut self) {
        for i in 0..self.right_drawer_panes.len() {
            self.trigger_drawer_refresh_pane(i);
        }
    }

    fn trigger_agent_usage_refresh(&mut self) {
        self.last_usage_fetch = Some(std::time::Instant::now());
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            let outcomes = agent_usage::collect_5h_usage().await;
            let _ = proxy.send_event(UserEvent::AgentUsageUpdated(outcomes));
        });
    }

    /// 本文プレビューを開く。```mermaid を含む本文は WebView で図として描画する（Raw でテキスト表示に戻せる）
    fn open_body_preview(&mut self, item: DrawerItem) {
        if self.config.features.embedded_browser
            && let Some(body) = item
                .body
                .as_deref()
                .filter(|b| markdown_contains_mermaid(b))
        {
            self.pending_browser_html =
                Some(render_markdown_to_html(&item.title, body, &self.theme));
        }
        self.right_drawer_open = true;
        self.drawer_preview_item = Some(item);
    }

    fn trigger_drawer_action(
        &mut self,
        pane_idx: usize,
        action_id: String,
        item_id: Option<String>,
        input: Option<String>,
    ) {
        let plugins = self.enabled_plugins();
        let Some(pane) = self.right_drawer_panes.get_mut(pane_idx) else {
            return;
        };
        let Some(plugin) = plugins.get(pane.plugin_idx).cloned() else {
            return;
        };
        pane.snapshot.is_loading = true;
        let proxy = self.proxy.clone();
        let cfg_json = serde_json::to_value(&plugin.config).unwrap_or(serde_json::Value::Null);
        self.rt.spawn(async move {
            let snapshot = invoke_plugin_action(
                &plugin.id,
                &plugin.name,
                &plugin.command,
                &plugin.args,
                &action_id,
                item_id,
                input,
                cfg_json,
            )
            .await;
            let _ = proxy.send_event(UserEvent::DrawerUpdated(snapshot));
        });
    }

    fn ordered_drawer_items(&self) -> Vec<DrawerItem> {
        self.focused_drawer_pane().snapshot.ordered_items()
    }

    fn selected_drawer_item(&self) -> Option<DrawerItem> {
        let ordered = self.ordered_drawer_items();
        ordered
            .get(self.focused_drawer_pane().selected_idx)
            .cloned()
    }

    fn hit_test_cell(&self, pos: Pos2) -> Option<(PaneId, usize, usize)> {
        if self.floating_browser_open {
            let (frame, _) = self.floating_browser_bounds_for_window();
            if rect_contains_pos(frame, pos) {
                return None;
            }
        }
        let pad = (
            self.config.appearance.window_padding_x,
            self.config.appearance.window_padding_y,
        );
        if self.floating_terminal_open {
            let rect = self.floating_terminal_terminal_rect?;
            return cell_in_rects([(FLOATING_PANE_ID, rect)], pos, self.cell_size, pad);
        }
        let area = self.terminal_area();
        if pos.x < area.x || pos.x >= area.x + area.width {
            return None;
        }
        cell_in_rects(
            self.manager.active_tab().visible_rects(area),
            pos,
            self.cell_size,
            pad,
        )
    }

    fn copy_selection(&mut self) {
        let Some((pane_id, start, end)) = self.mouse_sel.selection else {
            return;
        };
        if start == end {
            return;
        }
        let text = if let Some(pane) = self.overlay_runtime(pane_id) {
            pane.grid
                .lock()
                .ok()
                .map(|g| g.extract_text(start, end))
                .unwrap_or_default()
        } else if let Some(pane) = self.panes.get(&pane_id) {
            pane.grid
                .lock()
                .ok()
                .map(|g| g.extract_text(start, end))
                .unwrap_or_default()
        } else if self.config.features.multiplexer_mode
            && let Some(snap) = self.mux_snapshots.get(&pane_id)
        {
            snap.extract_text(start, end)
        } else {
            String::new()
        };
        if !text.is_empty()
            && let Some(cb) = &mut self.clipboard
            && cb.set_text(text).is_ok()
        {
            self.copy_toast = Some((
                "✓ Copied to clipboard".to_string(),
                std::time::Instant::now(),
            ));
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }

    fn paste_clipboard(&mut self) {
        let Some(cb) = &mut self.clipboard else {
            return;
        };
        if let Ok(text) = cb.get_text()
            && !text.is_empty()
        {
            let normalized = text.replace("\r\n", "\n");
            let focused = self.active_target_pane();
            if let Some(pane) = self.overlay_runtime_mut(focused) {
                let bracketed = if let Ok(mut g) = pane.grid.lock() {
                    g.reset_scroll();
                    g.bracketed_paste
                } else {
                    false
                };
                if bracketed {
                    let mut payload = Vec::with_capacity(normalized.len() + 12);
                    payload.extend_from_slice(b"\x1b[200~");
                    payload.extend_from_slice(normalized.as_bytes());
                    payload.extend_from_slice(b"\x1b[201~");
                    let _ = pane.pty.write_bytes(&payload);
                } else {
                    let _ = pane.pty.write_bytes(normalized.as_bytes());
                }
            } else if self.config.features.multiplexer_mode {
                let bracketed = self
                    .mux_snapshots
                    .get(&focused)
                    .is_some_and(|s| s.bracketed_paste);
                let payload = if bracketed {
                    let mut p = Vec::with_capacity(normalized.len() + 12);
                    p.extend_from_slice(b"\x1b[200~");
                    p.extend_from_slice(normalized.as_bytes());
                    p.extend_from_slice(b"\x1b[201~");
                    p
                } else {
                    normalized.into_bytes()
                };
                let _ = self.rt.block_on(send_request(
                    &mux_server_addr(),
                    &MuxRequest::ResetScroll { pane_id: focused },
                ));
                self.write_pane_bytes(focused, payload);
            } else if let Some(pane) = self.panes.get_mut(&focused) {
                let bracketed = if let Ok(mut g) = pane.grid.lock() {
                    g.reset_scroll();
                    g.bracketed_paste
                } else {
                    false
                };
                if bracketed {
                    let mut payload = Vec::with_capacity(normalized.len() + 12);
                    payload.extend_from_slice(b"\x1b[200~");
                    payload.extend_from_slice(normalized.as_bytes());
                    payload.extend_from_slice(b"\x1b[201~");
                    let _ = pane.pty.write_bytes(&payload);
                } else {
                    let _ = pane.pty.write_bytes(normalized.as_bytes());
                }
            }
        }
    }

    fn right_browser_bounds(&self) -> BrowserBounds {
        let (w, h) = if let Some(window) = &self.window {
            let size = window.inner_size();
            let scale = window.scale_factor() as f32;
            (
                (size.width as f32 / scale).max(100.0),
                (size.height as f32 / scale).max(100.0),
            )
        } else {
            (1200.0, 800.0)
        };
        let drawer_w = RIGHT_BROWSER_WIDTH.min(w * 0.55);
        let top_bar_h = 46.0_f32;
        BrowserBounds {
            x: (w - drawer_w) as f64,
            y: top_bar_h as f64,
            width: drawer_w as f64,
            height: (h - top_bar_h).max(40.0) as f64,
        }
    }

    fn floating_browser_bounds_for_window(&self) -> (CoreRect, BrowserBounds) {
        let (w, h) = self
            .window
            .as_ref()
            .map(|win| {
                let sz = win.inner_size().to_logical::<f32>(win.scale_factor());
                (sz.width.max(100.0), sz.height.max(100.0))
            })
            .unwrap_or((1200.0, 800.0));
        floating_browser_bounds(
            (w, h),
            self.config.features.floating_browser_position,
            FLOATING_BROWSER_TOOLBAR_HEIGHT,
        )
    }

    fn browser_callbacks_for_tab(&self, tab_id: u64) -> BrowserCallbacks {
        let proxy_load = self.proxy.clone();
        let proxy_title = self.proxy.clone();
        let proxy_shortcut = self.proxy.clone();
        BrowserCallbacks {
            on_page_load: Some(Box::new(move |_is_finished, url| {
                let _ = proxy_load.send_event(UserEvent::BrowserPageLoaded { tab_id, url });
            })),
            on_title_changed: Some(Box::new(move |title| {
                let _ = proxy_title.send_event(UserEvent::BrowserTitleChanged { tab_id, title });
            })),
            on_shortcut: Some(Box::new(move |shortcut| {
                let _ = proxy_shortcut.send_event(UserEvent::BrowserShortcut { tab_id, shortcut });
            })),
        }
    }

    fn sync_floating_browser_visibility(&self) {
        let active_idx = self.floating_browser_mgr.active_idx;
        let bounds = self
            .floating_browser_open
            .then(|| self.floating_browser_bounds_for_window().1);
        for (idx, tab) in self.floating_browser_mgr.tabs.iter().enumerate() {
            if let Some(browser) = &tab.browser {
                let visible = self.floating_browser_open && idx == active_idx;
                browser.set_visible(visible);
                if visible && let (Some(parent), Some(b)) = (&self.window, bounds) {
                    browser.sync_to_parent(parent, b);
                }
            }
        }
    }

    fn sync_floating_browser_url_bar(&mut self) {
        if let Some(tab) = self.floating_browser_mgr.active_tab() {
            let url = tab
                .browser
                .as_ref()
                .and_then(|b| b.current_url())
                .unwrap_or_else(|| tab.url.clone());
            let display = if browser::is_blank_url(&url) {
                String::new()
            } else {
                url
            };
            self.floating_browser_last_url = display.clone();
            self.floating_browser_url_input = display;
        } else {
            self.floating_browser_last_url.clear();
            self.floating_browser_url_input.clear();
        }
    }

    fn close_floating_browser(&mut self) {
        if self.floating_browser_open {
            self.floating_browser_open = false;
            self.floating_browser_url_focused = false;
            self.floating_browser_request_url_focus = false;
            self.floating_browser_clear_url_focus = false;
            self.sync_floating_browser_visibility();
            if let Some(window) = &self.window {
                focus_window_if_allowed(window);
                window.request_redraw();
            }
        }
    }

    fn open_new_floating_browser_tab(&mut self) {
        if !self.config.features.embedded_browser
            || !cfg!(any(target_os = "macos", target_os = "windows"))
        {
            return;
        }
        self.floating_browser_open = true;
        self.floating_browser_error = None;
        let tab_id = self
            .floating_browser_mgr
            .new_tab(browser::HTML_URL.to_string());
        self.pending_floating_browser_loads
            .push((tab_id, browser::HTML_URL.to_string()));
        self.sync_floating_browser_visibility();
        self.sync_floating_browser_url_bar();
        self.floating_browser_request_url_focus = true;
        if let Some(window) = &self.window {
            focus_window_if_allowed(window);
            window.request_redraw();
        }
    }

    fn close_floating_browser_tab(&mut self, idx: usize) {
        if let Some(mut removed) = self.floating_browser_mgr.close_tab(idx)
            && let Some(b) = removed.browser.take()
        {
            b.set_visible(false);
        }
        if self.floating_browser_mgr.is_empty() {
            self.close_floating_browser();
        } else {
            self.sync_floating_browser_visibility();
            self.sync_floating_browser_url_bar();
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }

    fn switch_floating_browser_tab(&mut self, idx: usize) {
        if self.floating_browser_mgr.switch_to(idx) {
            self.sync_floating_browser_visibility();
            self.sync_floating_browser_url_bar();
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }

    fn navigate_active_floating_browser_tab(&mut self, url: String) {
        self.floating_browser_open = true;
        self.floating_browser_error = None;
        self.floating_browser_url_input = url.clone();
        self.floating_browser_last_url = url.clone();
        if let Some(tab) = self.floating_browser_mgr.active_tab_mut() {
            tab.url = url.clone();
            let tab_id = tab.id;
            self.pending_floating_browser_loads.push((tab_id, url));
        } else {
            let tab_id = self.floating_browser_mgr.new_tab(url.clone());
            self.pending_floating_browser_loads.push((tab_id, url));
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn toggle_floating_browser(&mut self) {
        if self.floating_browser_open {
            self.close_floating_browser();
            return;
        }
        if !self.config.features.embedded_browser
            || !cfg!(any(target_os = "macos", target_os = "windows"))
        {
            return;
        }
        self.floating_browser_open = true;
        self.floating_browser_error = None;
        if self.floating_browser_mgr.is_empty() {
            self.open_new_floating_browser_tab();
            return;
        }
        self.sync_floating_browser_visibility();
        self.sync_floating_browser_url_bar();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn open_url_in_floating_browser(&mut self, url: String) {
        self.floating_browser_open = true;
        self.floating_browser_error = None;
        let (tab_id, _) = self
            .floating_browser_mgr
            .open_url_from_terminal(url.clone());
        self.pending_floating_browser_loads.push((tab_id, url));
        self.sync_floating_browser_visibility();
        self.sync_floating_browser_url_bar();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn handle_floating_browser_shortcut(&mut self, shortcut: BrowserShortcut) {
        match shortcut {
            BrowserShortcut::Close => self.close_floating_browser(),
            BrowserShortcut::UnfocusUrlBar => {
                self.floating_browser_url_focused = false;
                self.floating_browser_clear_url_focus = true;
            }
            BrowserShortcut::FocusUrlBar => {
                self.floating_browser_request_url_focus = true;
                if let Some(window) = &self.window {
                    focus_window_if_allowed(window);
                }
            }
            BrowserShortcut::NewTab => self.open_new_floating_browser_tab(),
            BrowserShortcut::CloseTab => {
                let idx = self.floating_browser_mgr.active_idx;
                self.close_floating_browser_tab(idx);
            }
            BrowserShortcut::NextTab => {
                if self.floating_browser_mgr.next_tab() {
                    self.sync_floating_browser_visibility();
                    self.sync_floating_browser_url_bar();
                }
            }
            BrowserShortcut::PrevTab => {
                if self.floating_browser_mgr.prev_tab() {
                    self.sync_floating_browser_visibility();
                    self.sync_floating_browser_url_bar();
                }
            }
            BrowserShortcut::Reload => {
                if let Some(tab) = self.floating_browser_mgr.active_tab()
                    && let Some(fb) = &tab.browser
                {
                    fb.reload();
                }
            }
            BrowserShortcut::Back => {
                if let Some(tab) = self.floating_browser_mgr.active_tab()
                    && let Some(fb) = &tab.browser
                {
                    fb.go_back();
                }
            }
            BrowserShortcut::Forward => {
                if let Some(tab) = self.floating_browser_mgr.active_tab()
                    && let Some(fb) = &tab.browser
                {
                    fb.go_forward();
                }
            }
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    /// WebView フォーカス中に押されたショートカット。タブが切り替わったら新しいタブの WebView に
    /// フォーカスを移し、隠れたウィンドウにキーが残って次の Ctrl+Tab 等が失われないようにする
    fn handle_floating_browser_shortcut_from_webview(&mut self, shortcut: BrowserShortcut) {
        self.handle_floating_browser_shortcut(shortcut);
        if self.floating_browser_open
            && matches!(
                shortcut,
                BrowserShortcut::NextTab | BrowserShortcut::PrevTab | BrowserShortcut::CloseTab
            )
            && let Some(fb) = self
                .floating_browser_mgr
                .active_tab()
                .and_then(|t| t.browser.as_ref())
        {
            fb.focus();
        }
    }

    fn open_url_by_config(&mut self, url: String) {
        let supports_embedded = cfg!(any(target_os = "macos", target_os = "windows"));
        match decide_link_open_target(
            self.config.features.url_open_target,
            false,
            self.config.features.embedded_browser,
            supports_embedded,
        ) {
            LinkOpenTarget::FloatingBrowser => self.open_url_in_floating_browser(url),
            LinkOpenTarget::RightDrawer => {
                self.close_floating_browser();
                self.right_drawer_open = true;
                self.pending_browser_url = Some(url);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            LinkOpenTarget::ExternalBrowser => open_url(&url),
        }
    }

    fn sync_browser_window(&self) {
        if let (Some(browser), Some(parent)) = (&self.browser, &self.window) {
            browser.sync_to_parent(parent, self.right_browser_bounds());
        }
        if self.floating_browser_open
            && let (Some(tab), Some(parent)) =
                (self.floating_browser_mgr.active_tab(), &self.window)
            && let Some(fb) = &tab.browser
        {
            let (_, bounds) = self.floating_browser_bounds_for_window();
            fb.sync_to_parent(parent, bounds);
        }
    }

    fn save_session(&self) {
        if let Some(path) = session_file_path() {
            let names: Vec<String> = self
                .manager
                .workspaces
                .iter()
                .map(|w| w.name.clone())
                .collect();
            save_session_names(&path, &names);
        }
    }

    fn cursor_look(&self) -> CursorLook {
        let phase =
            self.cursor_blink_epoch.elapsed().as_millis() / CURSOR_BLINK_INTERVAL.as_millis();
        CursorLook {
            style: self.config.appearance.cursor_style,
            blink: self.config.appearance.cursor_style_blink,
            phase_on: phase.is_multiple_of(2),
        }
    }

    /// ペインの OSC 0 / 2 のタイトルと OSC 7 のカレントディレクトリ
    fn pane_title_and_cwd(&self, pane_id: PaneId) -> (Option<String>, Option<String>) {
        if self.config.features.multiplexer_mode {
            return self
                .mux_snapshots
                .get(&pane_id)
                .map(|s| (s.title.clone(), s.cwd.clone()))
                .unwrap_or_default();
        }
        self.panes
            .get(&pane_id)
            .and_then(|p| p.grid.lock().ok().map(|g| (g.title.clone(), g.cwd.clone())))
            .unwrap_or_default()
    }

    /// セルが指すリンク（OSC 8 優先 + プレーンテキスト URL）
    fn link_at(&self, pane_id: PaneId, col: usize, row: usize) -> Option<HoveredLink> {
        if let Some(overlay) = self.overlay_runtime(pane_id) {
            return overlay.grid.lock().ok()?.link_at(col, row);
        }
        if self.config.features.multiplexer_mode {
            return self.mux_snapshots.get(&pane_id)?.link_at(col, row);
        }
        self.panes
            .get(&pane_id)?
            .grid
            .lock()
            .ok()?
            .link_at(col, row)
    }

    /// リンクを開くときに押す修飾キー（Ghostty と同じく Mac は Cmd、ほかは Ctrl）
    fn link_modifier_held(&self) -> bool {
        is_link_modifier_held(cfg!(target_os = "macos"), self.modifiers)
    }

    /// 修飾キー＋クリックでリンクを開く（Shift ありまたは非対応時は外部ブラウザ、それ以外は `url_open_target` に従う）
    fn open_terminal_link(&mut self, url: String, shift_held: bool) {
        let supports_embedded = cfg!(any(target_os = "macos", target_os = "windows"));
        match decide_link_open_target(
            self.config.features.url_open_target,
            shift_held,
            self.config.features.embedded_browser,
            supports_embedded,
        ) {
            LinkOpenTarget::FloatingBrowser => {
                self.open_url_in_floating_browser(url);
            }
            LinkOpenTarget::RightDrawer => {
                self.close_floating_browser();
                self.right_drawer_open = true;
                self.pending_browser_url = Some(url);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            LinkOpenTarget::ExternalBrowser => {
                open_url(&url);
            }
        }
    }

    /// 修飾キーを押しながら重ねているリンクを覚え、マウスの形を指に変える
    fn update_hovered_link(&mut self) {
        let hovered = (self.cursor_in_window && self.link_modifier_held())
            .then(|| self.hit_test_cell(self.cursor_pos))
            .flatten()
            .and_then(|(pane_id, col, row)| {
                self.link_at(pane_id, col, row).map(|link| (pane_id, link))
            });
        if hovered == self.hovered_link {
            return;
        }
        if let Some(window) = &self.window {
            window.set_cursor(if hovered.is_some() {
                winit::window::CursorIcon::Pointer
            } else {
                winit::window::CursorIcon::Default
            });
            window.request_redraw();
        }
        self.hovered_link = hovered;
    }

    /// カーソル退出・フォーカス喪失時に、別ワークスペースのプレビューやリンク下線が残らないよう消す
    fn clear_hover_state(&mut self) {
        let changed = clear_hover_previews(
            &mut self.hovered_ws_preview,
            &mut self.hovered_go_to_preview,
        ) | self.hovered_link.take().is_some();
        if changed && let Some(window) = &self.window {
            window.set_cursor(winit::window::CursorIcon::Default);
            window.request_redraw();
        }
    }

    fn set_clipboard_text(&mut self, text: &str) {
        if let Some(clipboard) = &mut self.clipboard {
            let _ = clipboard.set_text(text);
        }
    }

    /// OSC 52 でアプリに頼まれたクリップボードへの書き込みを反映する
    fn apply_clipboard_writes(&mut self) {
        if self.config.features.multiplexer_mode {
            let writes: Vec<(PaneId, u64, String)> = self
                .mux_snapshots
                .iter()
                .filter_map(|(id, snap)| snap.clipboard_write.clone().map(|(seq, t)| (*id, seq, t)))
                .filter(|(id, seq, _)| self.clipboard_applied.get(id).is_none_or(|done| seq > done))
                .collect();
            for (pane_id, seq, text) in writes {
                self.clipboard_applied.insert(pane_id, seq);
                self.set_clipboard_text(&text);
            }
            return;
        }
        let writes: Vec<String> = self
            .panes
            .values()
            .filter_map(|p| p.grid.lock().ok()?.clipboard_write.take())
            .map(|(_, text)| text)
            .collect();
        for text in writes {
            self.set_clipboard_text(&text);
        }
    }

    /// server につないだときに、それまでのクリップボードの書き込み・ベル・通知をもう一度扱わないよう通し番号を覚える
    fn seed_clipboard_applied(&mut self) {
        for (id, snap) in &self.mux_snapshots {
            let seq = snap.clipboard_write.as_ref().map_or(0, |(seq, _)| *seq);
            self.clipboard_applied.insert(*id, seq);
            let note_seq = snap.notification.as_ref().map_or(0, |n| n.0);
            let cmd_seq = snap.command_finished.map_or(0, |c| c.0);
            self.pane_signals_seen
                .insert(*id, (snap.bell_seq, note_seq, cmd_seq));
        }
    }

    /// ペインごとのベルの回数と最後の通知
    fn pane_signals(&self) -> Vec<PaneSignal> {
        if self.config.features.multiplexer_mode {
            return self
                .mux_snapshots
                .iter()
                .map(|(id, s)| (*id, s.bell_seq, s.notification.clone(), s.command_finished))
                .collect();
        }
        self.panes
            .iter()
            .filter_map(|(id, p)| {
                let g = p.grid.lock().ok()?;
                Some((*id, g.bell_seq, g.notification.clone(), g.command_finished))
            })
            .collect()
    }

    /// 新しく鳴ったベルと、新しく届いた通知を扱う。見ているペインのものは知らせない
    fn handle_pane_signals(&mut self) {
        let focused = self.manager.active_tab().focused_pane;
        for (pane_id, bell_seq, notification, command) in self.pane_signals() {
            let (seen_bell, seen_note, seen_cmd) = self
                .pane_signals_seen
                .get(&pane_id)
                .copied()
                .unwrap_or((0, 0, 0));
            let watching = self.window_focused && pane_id == focused;
            if bell_seq > seen_bell && self.config.features.bell {
                if !self.window_focused
                    && let Some(window) = &self.window
                {
                    request_attention_if_allowed(
                        window,
                        Some(winit::window::UserAttentionType::Informational),
                    );
                }
                if !watching {
                    self.bell_pending.insert(pane_id);
                    if self.config.features.bell_sound {
                        self.play_bell_sound();
                    }
                }
            }
            let note_seq = notification.as_ref().map_or(seen_note, |n| n.0);
            if let Some((seq, title, body)) = notification
                && seq > seen_note
                && self.config.features.desktop_notifications
                && !watching
            {
                self.show_notification(&title, &body, Some(pane_id));
            }
            let cmd_seq = command.map_or(seen_cmd, |c| c.0);
            let threshold = self.config.features.command_notify_after_secs;
            if let Some((seq, code, took)) = command
                && seq > seen_cmd
                && threshold > 0
                && took >= std::time::Duration::from_secs(threshold)
            {
                let msg = command_finished_message(code, took);
                if self.window_focused {
                    self.copy_toast = Some((msg, std::time::Instant::now()));
                } else if self.config.features.desktop_notifications {
                    self.show_notification("conductty", &msg, Some(pane_id));
                }
            }
            self.pane_signals_seen
                .insert(pane_id, (bell_seq, note_seq, cmd_seq));
        }
        if self.window_focused {
            self.bell_pending.remove(&focused);
            if self.agent_unseen_done.remove(&focused)
                && let Some(st) = self.agent_states.get_mut(&focused)
                && st.status == AgentStatus::Done
            {
                st.status = AgentStatus::Waiting;
            }
        }
    }

    /// ペインごとに 1 秒に 1 回までデスクトップの通知を出す（アプリが連続で送っても通知であふれないように）
    fn show_notification(&mut self, title: &str, body: &str, pane_id: Option<PaneId>) {
        let now = std::time::Instant::now();
        if !notification_due_for_pane(&self.last_notification_at, pane_id, now) {
            return;
        }
        self.last_notification_at.insert(pane_id, now);
        notify::send(
            if title.is_empty() { "conductty" } else { title },
            body,
            pane_id,
        );
    }

    /// 1 秒に 1 回まで通知音を鳴らす
    fn play_bell_sound(&mut self) {
        let now = std::time::Instant::now();
        if self
            .last_sound_at
            .is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(1))
        {
            return;
        }
        self.last_sound_at = Some(now);
        play_notification_sound();
    }

    fn pane_modes(&self, pane_id: PaneId) -> TerminalModes {
        if let Some(pane) = self.overlay_runtime(pane_id) {
            return pane.grid.lock().ok().map(|g| g.modes).unwrap_or_default();
        }
        if self.config.features.multiplexer_mode {
            return self
                .mux_snapshots
                .get(&pane_id)
                .map(|s| s.modes)
                .unwrap_or_default();
        }
        self.panes
            .get(&pane_id)
            .and_then(|p| p.grid.lock().ok().map(|g| g.modes))
            .unwrap_or_default()
    }

    fn write_pane_bytes(&mut self, pane_id: PaneId, bytes: Vec<u8>) {
        if let Some(pane) = self.overlay_runtime_mut(pane_id) {
            let _ = pane.pty.write_bytes(&bytes);
            return;
        }
        if self.config.features.multiplexer_mode {
            let _ = self.rt.block_on(send_request(
                &mux_server_addr(),
                &MuxRequest::WriteBytes { pane_id, bytes },
            ));
        } else if let Some(pane) = self.panes.get_mut(&pane_id) {
            let _ = pane.pty.write_bytes(&bytes);
        }
    }

    /// マウスの報告をアプリが求めていれば送る。送ったら true（選択などには使わない）
    /// Ghostty と同じく、Shift を押しているときは送らずに選択に使う
    fn report_mouse(&mut self, action: MouseAction, button: CoreMouseButton) -> bool {
        // ペインの外で離したときも、最後に報告したセルで離したことを送る
        let hit = self.hit_test_cell(self.cursor_pos).or(match action {
            MouseAction::Release => self.mouse_last_cell,
            _ => None,
        });
        let Some((pane_id, col, row)) = hit else {
            return false;
        };
        let modes = self.pane_modes(pane_id);
        if modes.mouse_tracking == MouseTracking::Off || self.modifiers.shift_key() {
            return false;
        }
        if action == MouseAction::Motion && self.mouse_last_cell == Some((pane_id, col, row)) {
            return true;
        }
        self.mouse_last_cell = Some((pane_id, col, row));
        let is_button = matches!(
            button,
            CoreMouseButton::Left | CoreMouseButton::Middle | CoreMouseButton::Right
        );
        match action {
            MouseAction::Press if is_button => {
                self.focus_pane(pane_id);
                self.mouse_button_down = Some(button);
            }
            MouseAction::Release => self.mouse_button_down = None,
            _ => {}
        }
        let ev = CoreMouseEvent {
            action,
            button,
            col,
            row,
            shift: false,
            alt: self.modifiers.alt_key(),
            ctrl: self.modifiers.control_key(),
        };
        if let Some(bytes) = encode_mouse(modes.mouse_tracking, modes.mouse_sgr, &ev) {
            self.write_pane_bytes(pane_id, bytes);
        }
        true
    }

    /// ウィンドウやペインのフォーカスが変わったら、求めているペインに CSI I / CSI O で知らせる (?1004)
    fn sync_focus_events(&mut self) {
        let target = self.window_focused.then(|| self.active_target_pane());
        if target == self.focus_reported {
            return;
        }
        if let Some(old) = self.focus_reported
            && self.pane_modes(old).focus_events
        {
            self.write_pane_bytes(old, b"\x1b[O".to_vec());
        }
        if let Some(new) = target
            && self.pane_modes(new).focus_events
        {
            self.write_pane_bytes(new, b"\x1b[I".to_vec());
        }
        self.focus_reported = target;
    }

    /// grid が OSC の色の問い合わせに今のテーマで答えるよう、テーマを渡す
    fn apply_theme_to_grids(&self) {
        for pane in self
            .floating_terminal
            .iter()
            .chain(self.quick_window.as_ref().map(|q| &q.runtime))
        {
            if let Ok(mut g) = pane.grid.lock() {
                g.set_theme(&self.theme);
            }
        }
        if self.config.features.multiplexer_mode {
            // grid は server にあるので、server にもテーマを切り替えてもらう
            let req = MuxRequest::SetTheme {
                theme: self.config.appearance.theme.clone(),
            };
            let _ = self.rt.block_on(send_request(&mux_server_addr(), &req));
            return;
        }
        for pane in self.panes.values() {
            if let Ok(mut g) = pane.grid.lock() {
                g.set_theme(&self.theme);
            }
        }
    }

    fn ensure_mux_server_and_attach(&mut self) {
        let mux_addr = mux_server_addr();
        // 起動したまま残った古い server とは画面のデータの形が違うため、つながずに案内を出す
        match self
            .rt
            .block_on(send_request(&mux_addr, &MuxRequest::Hello))
        {
            Ok(MuxResponse::Hello { protocol }) if protocol == MUX_PROTOCOL_VERSION => {}
            Ok(resp) => {
                // 版 1 の server は Hello を知らずエラーを返す
                let server = match resp {
                    MuxResponse::Hello { protocol } => protocol,
                    _ => 1,
                };
                let msg = format!(
                    "conductty-server の版 ({server}) がアプリ ({MUX_PROTOCOL_VERSION}) と合いません。\n古い conductty-server を終了してから開き直してください"
                );
                eprintln!("[conductty-mux] {msg}");
                self.mux_error = Some(msg);
                return;
            }
            // server が起動していない。下の Attach の失敗で起動する
            Err(_) => {}
        }
        if let Ok(MuxResponse::State { manager, snapshots }) = self
            .rt
            .block_on(send_request(&mux_addr, &MuxRequest::Attach))
        {
            self.manager = manager;
            self.mux_snapshots = snapshots.into_iter().collect();
            self.seed_clipboard_applied();
        } else {
            // サーバーが未起動ならバックグラウンドで起動して再接続
            let server_bin = if cfg!(target_os = "windows") {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("conductty-server.exe")))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| PathBuf::from("conductty-server.exe"))
            } else {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("conductty-server")))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| PathBuf::from("conductty-server"))
            };
            let mut server_cmd = Command::new(&server_bin);
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                server_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            match server_cmd.spawn() {
                Ok(_) => {
                    for _ in 0..20 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        if let Ok(MuxResponse::State { manager, snapshots }) = self
                            .rt
                            .block_on(send_request(&mux_addr, &MuxRequest::Attach))
                        {
                            self.manager = manager;
                            self.mux_snapshots = snapshots.into_iter().collect();
                            self.seed_clipboard_applied();
                            break;
                        }
                    }
                }
                Err(err) => {
                    eprintln!("[conductty] failed to spawn {server_bin:?}: {err}");
                }
            }
        }

        // バックグラウンドでサーバーの変更差分をロングポーリング同期（変化がない間は再描画しない）
        let proxy = self.proxy.clone();
        let mux_addr = mux_server_addr();
        self.rt.spawn(async move {
            let mut logged_err = false;
            let mut layout_seq: u64 = 0;
            let mut pane_gens: HashMap<PaneId, u64> = HashMap::new();
            let mut use_legacy_poll = false;
            loop {
                if use_legacy_poll {
                    tokio::time::sleep(std::time::Duration::from_millis(33)).await;
                    if let Ok(MuxResponse::State { manager, snapshots }) =
                        send_request(&mux_addr, &MuxRequest::PollSnapshots).await
                    {
                        let changed = snapshots
                            .iter()
                            .any(|(id, s)| pane_gens.get(id).copied() != Some(s.generation))
                            || pane_gens.len() != snapshots.len();
                        pane_gens.clear();
                        for (id, s) in &snapshots {
                            pane_gens.insert(*id, s.generation);
                        }
                        if changed
                            && proxy
                                .send_event(UserEvent::MuxDelta(Some(manager), snapshots))
                                .is_err()
                        {
                            break;
                        }
                    }
                    continue;
                }
                let req = MuxRequest::PollUpdates {
                    layout_seq,
                    pane_gens: pane_gens.iter().map(|(&k, &v)| (k, v)).collect(),
                };
                match send_request(&mux_addr, &req).await {
                    Ok(MuxResponse::Delta {
                        layout_seq: new_seq,
                        manager,
                        snapshots,
                    }) => {
                        logged_err = false;
                        layout_seq = new_seq;
                        for (id, snap) in &snapshots {
                            pane_gens.insert(*id, snap.generation);
                        }
                        if let Some(mgr) = &manager {
                            let alive: std::collections::HashSet<PaneId> = mgr
                                .workspaces
                                .iter()
                                .flat_map(|w| w.tabs.iter().flat_map(|t| t.all_panes()))
                                .collect();
                            pane_gens.retain(|id, _| alive.contains(id));
                        }
                        let has_change = manager.is_some() || !snapshots.is_empty();
                        if has_change {
                            if proxy
                                .send_event(UserEvent::MuxDelta(manager, snapshots))
                                .is_err()
                            {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                        }
                    }
                    Ok(MuxResponse::Error { .. }) => {
                        use_legacy_poll = true;
                    }
                    Ok(other) => {
                        if !logged_err {
                            eprintln!("[conductty-mux] PollUpdates unexpected: {other:?}");
                            logged_err = true;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    Err(e) => {
                        if !logged_err {
                            eprintln!("[conductty-mux] PollUpdates error: {e}");
                            logged_err = true;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                }
            }
        });
    }

    fn send_mux_action(&mut self, req: MuxRequest) {
        if let Ok(MuxResponse::State { manager, snapshots }) =
            self.rt.block_on(send_request(&mux_server_addr(), &req))
        {
            self.manager = manager;
            self.mux_snapshots = snapshots.into_iter().collect();
        }
    }

    fn focus_pane(&mut self, pane_id: PaneId) {
        if pane_id == FLOATING_PANE_ID || pane_id == QUICK_PANE_ID {
            return;
        }
        let prev = self.manager.active_tab().focused_pane;
        self.manager.active_tab_mut().focused_pane = pane_id;
        if self.config.features.multiplexer_mode && prev != pane_id {
            self.send_mux_action(MuxRequest::FocusPane { pane_id });
        }
    }

    fn jump_to_pane(&mut self, ws_idx: usize, tab_idx: usize, pane_id: PaneId) {
        if self.config.features.multiplexer_mode {
            // FocusPane が server 側で workspace/tab/focused_pane を一括更新するため、
            // SwitchWorkspace/SwitchTab を先に送って古い focused_pane の MuxDelta を誘発しない
            self.send_mux_action(MuxRequest::FocusPane { pane_id });
        } else {
            self.manager.switch_workspace(ws_idx);
            self.manager.switch_tab(tab_idx);
            self.manager.active_tab_mut().focused_pane = pane_id;
            self.sync_visible_pane_sizes();
        }
        self.left_drawer_selected_idx = self.manager.active_workspace;
    }

    fn run_palette_command(&mut self, command: PaletteCommand) {
        self.palette_open = false;
        self.palette_query.clear();
        self.palette_selected_idx = 0;
        match command {
            PaletteCommand::Run(action) => self.handle_action(action),
            PaletteCommand::Jump(ws_idx, tab_idx, pane_id) => {
                self.jump_to_pane(ws_idx, tab_idx, pane_id)
            }
            PaletteCommand::Theme(name) => {
                self.handle_ipc_request(MuxRequest::SetTheme {
                    theme: name.to_string(),
                });
                // `conductty theme <name>` と同じく設定にも書き、Reload Config や再起動で戻らないようにする
                let msg = match AppConfig::save_theme_to_config(name) {
                    Ok(_) => format!("Theme: {name}"),
                    Err(err) => format!("Theme applied but not saved: {err}"),
                };
                self.copy_toast = Some((msg, std::time::Instant::now()));
            }
        }
    }

    fn jump_to_go_to_item(&mut self, item: &GoToItem) {
        self.jump_to_pane(item.ws_idx, item.tab_idx, item.pane_id);
        self.go_to_open = false;
        self.go_to_query.clear();
        self.go_to_selected_idx = 0;
    }

    fn send_text_to_focused_pane(&mut self, text: &str) {
        let focused = self.active_target_pane();
        self.send_text_to_pane(focused, text);
    }

    fn send_text_to_pane(&mut self, target: PaneId, text: &str) {
        if let Some(pane) = self.overlay_runtime_mut(target) {
            let bracketed = pane.grid.lock().map(|g| g.bracketed_paste).unwrap_or(false);
            if bracketed {
                let wrapped = format!("\x1b[200~{text}\x1b[201~");
                let _ = pane.pty.write_bytes(wrapped.as_bytes());
            } else {
                let _ = pane.pty.write_bytes(text.as_bytes());
            }
            return;
        }
        if self.config.features.multiplexer_mode {
            let bracketed = self
                .mux_snapshots
                .get(&target)
                .is_some_and(|s| s.bracketed_paste);
            let payload = if bracketed {
                format!("\x1b[200~{text}\x1b[201~")
            } else {
                text.to_string()
            };
            self.send_mux_action(MuxRequest::WriteBytes {
                pane_id: target,
                bytes: payload.into_bytes(),
            });
        } else if let Some(pane) = self.panes.get_mut(&target) {
            let bracketed = pane.grid.lock().map(|g| g.bracketed_paste).unwrap_or(false);
            if bracketed {
                let wrapped = format!("\x1b[200~{text}\x1b[201~");
                let _ = pane.pty.write_bytes(wrapped.as_bytes());
            } else {
                let _ = pane.pty.write_bytes(text.as_bytes());
            }
        }
    }

    fn send_prompt_to_pane(&mut self, target: PaneId, prompt: &str) {
        self.send_text_to_pane(target, prompt);
        if self.config.features.multiplexer_mode {
            self.send_mux_action(MuxRequest::WriteBytes {
                pane_id: target,
                bytes: b"\r".to_vec(),
            });
        } else if let Some(pane) = self.panes.get_mut(&target) {
            let _ = pane.pty.write_bytes(b"\r");
        }
    }

    fn trigger_review_refresh(&mut self) {
        let focused = self.manager.active_tab().focused_pane;
        let mut candidate_cwds: Vec<PathBuf> = Vec::new();
        if let Some(c) = self.pane_title_and_cwd(focused).1 {
            candidate_cwds.push(PathBuf::from(c));
        }
        for tab in &self.manager.active_workspace().tabs {
            for pid in tab.all_panes() {
                if pid != focused
                    && let Some(c) = self.pane_title_and_cwd(pid).1
                {
                    candidate_cwds.push(PathBuf::from(c));
                }
            }
        }
        if let Ok(cur) = std::env::current_dir() {
            candidate_cwds.push(cur);
        }
        let cwd = candidate_cwds
            .iter()
            .find(|p| p.join(".git").exists())
            .or_else(|| candidate_cwds.first())
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let scope = self.review.scope;
        self.review.loading = true;
        let proxy = self.proxy.clone();
        self.rt.spawn_blocking(move || {
            let snap = review::load_review_snapshot(&cwd, scope);
            let _ = proxy.send_event(UserEvent::ReviewDiffLoaded(snap));
        });
    }

    fn find_active_ai_pane_in_workspace(&mut self) -> Option<PaneId> {
        self.refresh_agent_states_inner(true);
        let ws = self.manager.active_workspace();
        let active_tab = &ws.tabs[ws.active_tab];
        for pane_id in active_tab.all_panes() {
            if let Some(st) = self.agent_states.get(&pane_id)
                && matches!(
                    st.kind,
                    term_core::agent::AgentKind::ClaudeCode
                        | term_core::agent::AgentKind::Codex
                        | term_core::agent::AgentKind::Antigravity
                        | term_core::agent::AgentKind::GeminiCli
                        | term_core::agent::AgentKind::OpenCode
                )
            {
                return Some(pane_id);
            }
        }
        for tab in &ws.tabs {
            for pane_id in tab.all_panes() {
                if let Some(st) = self.agent_states.get(&pane_id)
                    && matches!(
                        st.kind,
                        term_core::agent::AgentKind::ClaudeCode
                            | term_core::agent::AgentKind::Codex
                            | term_core::agent::AgentKind::Antigravity
                            | term_core::agent::AgentKind::GeminiCli
                            | term_core::agent::AgentKind::OpenCode
                    )
                {
                    return Some(pane_id);
                }
            }
        }
        None
    }

    fn submit_review_to_ai(&mut self) {
        let (Some(repo_root), Some(review_file)) = (
            self.review.repo_root.clone(),
            self.review.review_file.clone(),
        ) else {
            return;
        };
        for t in &mut self.review.state.threads {
            if !t.resolved {
                t.submitted = true;
            }
        }
        self.review.state.status = review::ReviewStatus::AiWorking;
        self.review.state.last_error = None;
        if let Err(err) = review::save_review_state(&review_file, &self.review.state) {
            self.review.error = Some(err);
            return;
        }
        self.review.last_file_mtime = std::fs::metadata(&review_file)
            .and_then(|m| m.modified())
            .ok();
        self.review.last_poll = std::time::Instant::now();

        let prompt = review::build_ai_review_prompt(&review_file, &self.review.state);
        if let Some(ai_pane_id) = self.find_active_ai_pane_in_workspace() {
            self.send_prompt_to_pane(ai_pane_id, &prompt);
        } else {
            let proxy = self.proxy.clone();
            self.rt.spawn_blocking(move || {
                let res = review::run_headless_ai_review(&repo_root, &review_file, &prompt);
                let _ = proxy.send_event(UserEvent::ReviewAiDone(res));
            });
        }
    }

    fn cleanup_closed_pane(&mut self, pane_id: PaneId) {
        self.panes.remove(&pane_id);
        self.agent_states.remove(&pane_id);
        self.last_agent_grid_gen.remove(&pane_id);
        self.agent_unseen_done.remove(&pane_id);
        self.agent_notified_at.retain(|(pid, _), _| *pid != pane_id);
        self.mux_last_sizes.remove(&pane_id);
        self.kitty_textures.retain(|(pid, _), _| *pid != pane_id);
    }

    fn schedule_deferred_agent_scan(&mut self) {
        if let Some(next) =
            deferred_agent_scan_deadline(self.agent_scan_deferred, self.last_agent_scan)
        {
            self.pending_redraw_deadline =
                Some(self.pending_redraw_deadline.map_or(next, |d| d.min(next)));
        }
    }

    fn refresh_agent_states(&mut self) {
        self.refresh_agent_states_inner(false);
    }

    fn refresh_agent_states_inner(&mut self, force: bool) {
        if !force && should_throttle_agent_scan(self.last_agent_scan.elapsed()) {
            self.agent_scan_deferred = true;
            return;
        }
        self.agent_scan_deferred = false;
        self.last_agent_scan = std::time::Instant::now();
        let now_ms = self.agent_scan_start.elapsed().as_millis() as u64;
        let focused = self.manager.active_tab().focused_pane;
        let active_ws = self.manager.active_workspace;
        let mut next_states = HashMap::new();
        let mut next_gens = HashMap::new();
        let mut alerts = AgentAlerts::default();
        // プロセスツリーは判定し直すペインが出たときに全ペイン分を 1 回だけ取る
        let pane_roots: Vec<(PaneId, u32)> = if self.config.features.multiplexer_mode {
            self.mux_snapshots
                .iter()
                .filter_map(|(&id, s)| s.shell_pid.map(|pid| (id, pid)))
                .collect()
        } else {
            self.panes
                .iter()
                .filter_map(|(&id, rt)| rt.pty.pid().map(|pid| (id, pid)))
                .collect()
        };
        let mut procs: Option<Vec<term_core::proc::ProcessInfo>> = None;

        for (ws_idx, ws) in self.manager.workspaces.iter().enumerate() {
            for (tab_idx, tab) in ws.tabs.iter().enumerate() {
                for pane_id in tab.all_panes() {
                    let watching = self.window_focused && pane_id == focused;
                    let prev = self.agent_states.get(&pane_id);
                    let prev_gen = self.last_agent_grid_gen.get(&pane_id).copied();
                    let rescan = agent_needs_time_rescan(prev, now_ms);

                    let (snap_opt, gen_opt) = if self.config.features.multiplexer_mode {
                        let snap = self.mux_snapshots.get(&pane_id);
                        let cur_gen = snap.map(|s| s.generation);
                        if cur_gen.is_some() && cur_gen == prev_gen && !rescan {
                            if let Some(g) = cur_gen {
                                next_gens.insert(pane_id, g);
                            }
                            if let Some(st) = prev {
                                next_states.insert(
                                    pane_id,
                                    clear_unseen_done_if_watching(
                                        watching,
                                        pane_id,
                                        st,
                                        &mut self.agent_unseen_done,
                                        &mut self.agent_notified_at,
                                    ),
                                );
                            }
                            continue;
                        }
                        (snap.cloned(), cur_gen)
                    } else if let Some(rt) = self.panes.get(&pane_id) {
                        if let Ok(g) = rt.grid.lock() {
                            let cur_gen = g.generation;
                            if Some(cur_gen) == prev_gen && !rescan {
                                next_gens.insert(pane_id, cur_gen);
                                if let Some(st) = prev {
                                    next_states.insert(
                                        pane_id,
                                        clear_unseen_done_if_watching(
                                            watching,
                                            pane_id,
                                            st,
                                            &mut self.agent_unseen_done,
                                            &mut self.agent_notified_at,
                                        ),
                                    );
                                }
                                continue;
                            }
                            (Some(g.snapshot()), Some(cur_gen))
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    };

                    if let Some(g) = gen_opt {
                        next_gens.insert(pane_id, g);
                    }
                    let Some(snap) = snap_opt else {
                        continue;
                    };
                    let (lines, hash) = snapshot_visible_lines(&snap);
                    let pane_procs: &[term_core::proc::ProcessInfo] = if snap.shell_pid.is_some() {
                        procs.get_or_insert_with(|| {
                            let inst = if self.config.features.multiplexer_mode {
                                mux_server_addr()
                            } else {
                                ipc_addr()
                            };
                            term_core::proc::scan_pane_descendants(&pane_roots, Some(inst.as_str()))
                        })
                    } else {
                        &[]
                    };
                    if let Some(mut detected) = detect_pane_agent(
                        pane_procs,
                        snap.shell_pid,
                        snap.agent_status.as_ref(),
                        hash,
                        lines.last().map(String::as_str),
                        now_ms,
                        prev,
                    ) {
                        let view = PaneView {
                            watching,
                            in_view: self.window_focused
                                && ws_idx == active_ws
                                && tab_idx == ws.active_tab,
                        };
                        alerts.observe(
                            pane_id,
                            prev.map(|p| p.status),
                            &mut detected,
                            view,
                            &ws.name,
                            &mut self.agent_unseen_done,
                            &mut self.agent_notified_at,
                            std::time::Instant::now(),
                        );
                        next_states.insert(pane_id, detected);
                    } else {
                        self.agent_unseen_done.remove(&pane_id);
                    }
                }
            }
        }
        self.agent_states = next_states;
        self.last_agent_grid_gen = next_gens;
        let effects = alerts.effects(&self.config.features, self.window_focused);
        self.bell_pending.extend(effects.bell_panes);
        if effects.bell_sound {
            self.play_bell_sound();
        }
        if effects.request_attention
            && let Some(window) = &self.window
        {
            request_attention_if_allowed(
                window,
                Some(winit::window::UserAttentionType::Informational),
            );
        }
        if let Some((pane_id, title, body)) = effects.notification {
            self.show_notification(&title, &body, pane_id);
        }
    }

    fn step_tab(&mut self, delta: isize) {
        let ws = self.manager.active_workspace();
        let len = ws.tabs.len();
        if len <= 1 {
            return;
        }
        let next = (ws.active_tab as isize + delta).rem_euclid(len as isize) as usize;
        if self.config.features.multiplexer_mode {
            self.send_mux_action(MuxRequest::SwitchTab { idx: next });
        } else {
            self.manager.switch_tab(next);
        }
    }

    fn handle_action(&mut self, action: Action) {
        let area = self.terminal_area();
        if self.config.features.multiplexer_mode {
            match action {
                Action::SplitRight => {
                    self.send_mux_action(MuxRequest::SpawnPane {
                        kind: SpawnKind::SplitRight,
                    });
                    return;
                }
                Action::SplitDown => {
                    self.send_mux_action(MuxRequest::SpawnPane {
                        kind: SpawnKind::SplitDown,
                    });
                    return;
                }
                Action::ResizeSplit(dir) => {
                    self.send_mux_action(MuxRequest::ResizeSplit { dir });
                    return;
                }
                Action::NewTab => {
                    self.send_mux_action(MuxRequest::SpawnPane {
                        kind: SpawnKind::NewTab,
                    });
                    return;
                }
                Action::NextTab => {
                    self.step_tab(1);
                    return;
                }
                Action::PrevTab => {
                    self.step_tab(-1);
                    return;
                }
                Action::NewWorkspace => {
                    self.send_mux_action(MuxRequest::SpawnPane {
                        kind: SpawnKind::NewWorkspace,
                    });
                    self.left_drawer_selected_idx = self.manager.active_workspace;
                    self.router.mode = InputMode::Normal;
                    return;
                }
                Action::ToggleZoom => {
                    self.send_mux_action(MuxRequest::ToggleZoom);
                    return;
                }
                Action::LeftDrawerSelect => {
                    self.send_mux_action(MuxRequest::SwitchWorkspace {
                        idx: self.left_drawer_selected_idx,
                    });
                    self.router.mode = InputMode::Normal;
                    return;
                }
                Action::LeftDrawerCloseWorkspace => {
                    self.send_mux_action(MuxRequest::CloseWorkspace {
                        idx: self.left_drawer_selected_idx,
                    });
                    if self.left_drawer_selected_idx >= self.manager.workspaces.len() {
                        self.left_drawer_selected_idx = self.manager.workspaces.len() - 1;
                    }
                    return;
                }
                Action::GotoSplit(dir) => {
                    self.manager.active_tab_mut().goto_split(dir, area);
                    let focused = self.manager.active_tab().focused_pane;
                    self.send_mux_action(MuxRequest::FocusPane { pane_id: focused });
                    return;
                }
                _ => {}
            }
        }

        match action {
            Action::SplitRight => {
                if let Some(new_id) = self.spawn_pane_for_split(Some(SplitDirection::Horizontal)) {
                    self.manager
                        .active_tab_mut()
                        .split_focused(new_id, SplitDirection::Horizontal);
                    self.sync_visible_pane_sizes();
                }
            }
            Action::SplitDown => {
                if let Some(new_id) = self.spawn_pane_for_split(Some(SplitDirection::Vertical)) {
                    self.manager
                        .active_tab_mut()
                        .split_focused(new_id, SplitDirection::Vertical);
                    self.sync_visible_pane_sizes();
                }
            }
            Action::GotoSplit(dir) => {
                self.manager.active_tab_mut().goto_split(dir, area);
            }
            Action::ResizeSplit(dir) => {
                self.manager.active_tab_mut().resize_focused(dir, 0.05);
            }
            Action::ToggleZoom => {
                self.manager.active_tab_mut().toggle_zoom();
            }
            Action::OpenPaneMode => {
                self.pane_mode_active = !self.pane_mode_active;
            }
            Action::ToggleKeybindHints => {
                self.keybind_hints_open = !self.keybind_hints_open;
                if self.keybind_hints_open {
                    self.keybind_hints_scroll_offset = 0.0;
                }
            }
            Action::OpenCommandPalette => {
                self.palette_open = !self.palette_open;
                if self.palette_open {
                    self.go_to_open = false;
                    self.floating_plugin_idx = None;
                    self.keybind_hints_open = false;
                    self.palette_query.clear();
                    self.palette_selected_idx = 0;
                }
            }
            Action::OpenGoTo => {
                self.go_to_open = !self.go_to_open;
                if self.go_to_open {
                    self.palette_open = false;
                    self.floating_plugin_idx = None;
                    self.keybind_hints_open = false;
                    self.go_to_filtering = false;
                    self.go_to_query.clear();
                    let items = filtered_go_to_items(&self.manager, "");
                    self.go_to_selected_idx = initial_go_to_selected_idx(&items);
                    self.go_to_scroll_pending = true;
                }
            }
            Action::ToggleFloatingPlugin(plugin_idx) => {
                let is_review = self
                    .config
                    .plugins
                    .get(plugin_idx)
                    .is_some_and(|p| p.id == "review");
                if is_review {
                    self.go_to_open = false;
                    self.keybind_hints_open = false;
                    self.floating_plugin_idx = None;
                    if let Some(rw) = &self.review_window {
                        focus_window_if_allowed(&rw.window);
                        rw.window.request_redraw();
                    } else {
                        self.pending_open_review_window = true;
                    }
                    self.trigger_review_refresh();
                    return;
                }
                if self.floating_plugin_idx == Some(plugin_idx) {
                    self.floating_plugin_idx = None;
                    self.floating_plugin_filtering = false;
                    self.floating_plugin_query.clear();
                    self.floating_plugin_selected_idx = 0;
                } else {
                    self.go_to_open = false;
                    self.keybind_hints_open = false;
                    self.floating_plugin_idx = Some(plugin_idx);
                    self.floating_plugin_filtering = false;
                    self.floating_plugin_query.clear();
                    self.floating_plugin_selected_idx = 0;
                    self.trigger_floating_plugin_fetch(plugin_idx);
                }
            }
            Action::ToggleLeftDrawer => {
                if self.config.features.left_drawer_mode == LeftDrawerMode::Hidden {
                    self.router.mode = InputMode::Normal;
                    return;
                }
                self.left_drawer_mode = LeftDrawerMode::Always;
                self.left_drawer_selected_idx = self.manager.active_workspace;
            }
            Action::ToggleLeftDrawerCollapse => {
                if self.config.features.left_drawer_mode == LeftDrawerMode::Collapsed {
                    self.left_drawer_mode = match self.left_drawer_mode {
                        LeftDrawerMode::Always => LeftDrawerMode::Collapsed,
                        LeftDrawerMode::Collapsed | LeftDrawerMode::Hidden => {
                            LeftDrawerMode::Always
                        }
                    };
                }
                self.router.mode = InputMode::Normal;
            }
            Action::ExitLeftDrawerMode => {
                self.router.mode = InputMode::Normal;
            }
            Action::LeftDrawerNext => {
                let len = self.manager.workspaces.len();
                if len > 0 {
                    self.left_drawer_selected_idx =
                        (self.left_drawer_selected_idx + 1).min(len - 1);
                }
            }
            Action::LeftDrawerPrev => {
                self.left_drawer_selected_idx = self.left_drawer_selected_idx.saturating_sub(1);
            }
            Action::LeftDrawerSelect => {
                self.manager.switch_workspace(self.left_drawer_selected_idx);
                self.router.mode = InputMode::Normal;
            }
            Action::NewWorkspace => {
                if let Some(new_id) = self.spawn_pane() {
                    let num = self.manager.workspaces.len();
                    let idx = self.manager.add_workspace(format!("Dev {num}"), new_id);
                    self.left_drawer_selected_idx = idx;
                    self.router.mode = InputMode::Normal;
                }
            }
            Action::LeftDrawerRename => {
                let idx = self.left_drawer_selected_idx;
                if let Some(ws) = self.manager.workspaces.get(idx) {
                    self.rename_buf = ws.name.clone();
                    self.renaming_workspace_idx = Some(idx);
                }
            }
            Action::LeftDrawerCloseWorkspace => {
                let idx = self.left_drawer_selected_idx;
                let closed = self.manager.close_workspace(idx);
                for pid in closed {
                    self.cleanup_closed_pane(pid);
                }
                if self.left_drawer_selected_idx >= self.manager.workspaces.len() {
                    self.left_drawer_selected_idx = self.manager.workspaces.len() - 1;
                }
            }
            Action::NewTab => {
                if let Some(new_id) = self.spawn_pane() {
                    self.manager.add_tab(new_id);
                }
            }
            Action::NextTab => self.step_tab(1),
            Action::PrevTab => self.step_tab(-1),
            Action::RenameTab => {
                let ws_idx = self.manager.active_workspace;
                let tab_idx = self.manager.active_workspace().active_tab;
                let current = self.manager.active_tab().name.clone().unwrap_or_default();
                self.rename_modal = Some((RenameTarget::Tab { ws_idx, tab_idx }, current));
            }
            Action::RenamePane => {
                let pane_id = self.manager.active_tab().focused_pane;
                let current = self
                    .manager
                    .pane_name(pane_id)
                    .unwrap_or_default()
                    .to_string();
                self.rename_modal = Some((RenameTarget::Pane(pane_id), current));
            }
            Action::ToggleRightDrawer => {
                if !self.config.features.right_drawer {
                    self.router.mode = InputMode::Normal;
                    return;
                }
                self.right_drawer_open = true;
                let mut to_refresh = Vec::new();
                for (i, pane) in self.right_drawer_panes.iter_mut().enumerate() {
                    pane.selected_idx = 0;
                    pane.scroll_to_selected = true;
                    if pane.snapshot.sections.is_empty() && !pane.snapshot.is_loading {
                        to_refresh.push(i);
                    }
                }
                for i in to_refresh {
                    self.trigger_drawer_refresh_pane(i);
                }
            }
            Action::CloseRightDrawer => {
                if self.browser.take().is_some() {
                    self.drawer_preview_item = None;
                    if let Some(window) = &self.window {
                        focus_window_if_allowed(window);
                    }
                    return;
                }
                if self.drawer_preview_item.take().is_some()
                    || self.focused_drawer_pane_mut().input_action.take().is_some()
                {
                    return;
                }
                self.right_drawer_open = false;
                self.router.mode = InputMode::Normal;
            }
            Action::DrawerNext => {
                let pane = self.focused_drawer_pane_mut();
                let len = pane.snapshot.total_items();
                if len > 0 {
                    pane.selected_idx = (pane.selected_idx + 1).min(len - 1);
                    pane.scroll_to_selected = true;
                }
            }
            Action::DrawerPrev => {
                let pane = self.focused_drawer_pane_mut();
                pane.selected_idx = pane.selected_idx.saturating_sub(1);
                pane.scroll_to_selected = true;
            }
            Action::DrawerOpen => {
                if let Some(item) = self.selected_drawer_item() {
                    if !item.url.is_empty() {
                        open_url(&item.url);
                    } else if item.body.as_ref().is_some_and(|b| !b.is_empty()) {
                        self.open_body_preview(item);
                    } else if let Some(first_act) = item.actions.first() {
                        let pane_idx = self.focused_drawer_pane;
                        if first_act.needs_input {
                            let pane = self.focused_drawer_pane_mut();
                            pane.input_action = Some((
                                first_act.id.clone(),
                                Some(item.id.clone()),
                                first_act.input_placeholder.clone().unwrap_or_default(),
                            ));
                            pane.input_buf.clear();
                        } else {
                            self.trigger_drawer_action(
                                pane_idx,
                                first_act.id.clone(),
                                Some(item.id.clone()),
                                None,
                            );
                        }
                    }
                }
            }
            Action::DrawerPreview => {
                if self.drawer_preview_item.take().is_some() {
                    if self.browser.take().is_some()
                        && let Some(window) = &self.window
                    {
                        focus_window_if_allowed(window);
                    }
                    return;
                }
                if let Some(item) = self.selected_drawer_item() {
                    if item.body.as_ref().is_some_and(|b| !b.is_empty()) {
                        self.open_body_preview(item);
                    } else if !item.url.is_empty() {
                        self.open_url_by_config(item.url);
                    }
                }
            }
            Action::DrawerSendToPane => {
                if let Some(item) = self.selected_drawer_item() {
                    let text = format_item_for_pane(&item);
                    self.send_text_to_focused_pane(&text);
                    self.right_drawer_open = false;
                    self.router.mode = InputMode::Normal;
                }
            }
            Action::DrawerRefresh => {
                self.trigger_drawer_refresh_all();
            }
            Action::DrawerNextPane => {
                let count = self.right_drawer_panes.len();
                if count > 1 {
                    self.focused_drawer_pane = (self.focused_drawer_pane + 1) % count;
                }
            }
            Action::DrawerPrevPane => {
                let count = self.right_drawer_panes.len();
                if count > 1 {
                    self.focused_drawer_pane = (self.focused_drawer_pane + count - 1) % count;
                }
            }
            Action::DrawerToggleZoom => {
                if self.right_drawer_panes.len() > 1 {
                    self.drawer_zoomed = !self.drawer_zoomed;
                } else {
                    self.drawer_zoomed = false;
                }
            }
            Action::Copy => {
                self.copy_selection();
                self.mouse_sel.selection = None;
            }
            Action::Paste => {
                self.paste_clipboard();
            }
            Action::JumpToPrompt(delta) => {
                let focused = self.active_target_pane();
                if let Some(pane) = self.overlay_runtime(focused) {
                    if let Ok(mut g) = pane.grid.lock() {
                        g.jump_to_prompt(delta as isize);
                    }
                } else if self.config.features.multiplexer_mode {
                    self.send_mux_action(MuxRequest::JumpToPrompt {
                        pane_id: focused,
                        delta: delta as isize,
                    });
                } else if let Some(pane) = self.panes.get(&focused)
                    && let Ok(mut g) = pane.grid.lock()
                {
                    g.jump_to_prompt(delta as isize);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            Action::ToggleFloatingTerminal => {
                self.toggle_floating_terminal();
            }
            Action::ToggleFloatingBrowser => {
                self.toggle_floating_browser();
            }
            Action::ReloadConfig => {
                let new_cfg = AppConfig::load();
                self.theme = new_cfg.resolve_theme();
                self.apply_theme_to_grids();
                self.router = InputRouter::from_config(&new_cfg);
                self.left_drawer_mode = new_cfg.features.left_drawer_mode;
                if new_cfg.keybinds.floating_terminal.trim().is_empty() {
                    self.close_floating_terminal();
                }
                if new_cfg.keybinds.quick_terminal.trim().is_empty() {
                    self.close_quick_terminal();
                }
                if !new_cfg.features.right_drawer {
                    self.right_drawer_open = false;
                    self.browser = None;
                } else if !new_cfg.features.embedded_browser {
                    self.browser = None;
                }
                if !new_cfg.features.embedded_browser {
                    self.floating_browser_mgr = FloatingBrowserManager::new();
                    self.floating_browser_open = false;
                    self.floating_browser_url_focused = false;
                    self.floating_browser_request_url_focus = false;
                    self.floating_browser_clear_url_focus = false;
                }
                if !new_cfg.features.kitty_graphics {
                    self.kitty_textures.clear();
                }
                self.drawer_cache.clear();
                self.floating_plugin_idx = None;
                self.floating_plugin_filtering = false;
                self.floating_plugin_query.clear();
                self.floating_plugin_selected_idx = 0;
                let (new_panes, new_ratios) = build_right_drawer_panes(&new_cfg);
                self.right_drawer_panes = new_panes;
                self.right_drawer_ratios = new_ratios;
                self.focused_drawer_pane = self
                    .focused_drawer_pane
                    .min(self.right_drawer_panes.len().saturating_sub(1));
                if self.right_drawer_panes.len() <= 1 {
                    self.drawer_zoomed = false;
                }
                configure_fonts(&self.egui_ctx, &new_cfg.appearance.font_families);
                if let Some(gpu) = &mut self.gpu
                    && let Some(tr) = gpu
                        .egui_renderer
                        .callback_resources
                        .get_mut::<TermTextRenderer>()
                {
                    tr.set_families(&new_cfg.appearance.font_families);
                }
                apply_theme_visuals(&self.egui_ctx, &self.theme);
                if let Some(window) = &self.window {
                    win_backdrop::apply(window, new_cfg.appearance.background_opacity);
                }
                self.config = new_cfg;
                self.sync_quick_terminal_hotkey();
                self.sync_browser_window();
            }
            Action::EnterPaneMoveMode
            | Action::ExitPaneMoveMode
            | Action::EnterPaneResizeMode
            | Action::ExitPaneResizeMode => {}
        }
    }

    fn handle_quick_window_event(&mut self, event: WindowEvent) {
        let Some(mut q) = self.quick_window.take() else {
            return;
        };

        let response = q.egui_state.on_window_event(&q.window, &event);
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            q.window.request_redraw();
        }

        let mut close_now = false;
        match event {
            WindowEvent::CloseRequested => {
                close_now = true;
            }
            WindowEvent::Focused(focused) => {
                if focused {
                    q.has_focused = true;
                } else {
                    q.modifiers = ModifiersState::empty();
                    if q.has_focused {
                        close_now = true;
                    }
                }
            }
            WindowEvent::Resized(size) => {
                q.gpu.resize(size.width, size.height);
                q.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                q.modifiers = new_mods.state();
                update_quick_hovered_link(
                    &mut q,
                    self.config.appearance.window_padding_x,
                    self.config.appearance.window_padding_y,
                );
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = q.window.scale_factor() as f32;
                q.cursor_pos = Pos2::new(position.x as f32 / scale, position.y as f32 / scale);
                update_quick_hovered_link(
                    &mut q,
                    self.config.appearance.window_padding_x,
                    self.config.appearance.window_padding_y,
                );
                if q.selecting
                    && let Some((col, row)) = quick_hit_test_cell(
                        &q,
                        self.config.appearance.window_padding_x,
                        self.config.appearance.window_padding_y,
                    )
                    && let Some((start, _)) = q.selection
                {
                    q.selection = Some((start, (col, row)));
                    q.window.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Left, ElementState::Pressed) => {
                    if let Some(link) = q.hovered_link.clone() {
                        self.open_terminal_link(link.url, q.modifiers.shift_key());
                    } else if let Some((col, row)) = quick_hit_test_cell(
                        &q,
                        self.config.appearance.window_padding_x,
                        self.config.appearance.window_padding_y,
                    ) {
                        q.selection = Some(((col, row), (col, row)));
                        q.selecting = true;
                        q.window.request_redraw();
                    }
                }
                (MouseButton::Left, ElementState::Released) if q.selecting => {
                    q.selecting = false;
                    if let Some((start, end)) = q.selection {
                        if start == end {
                            q.selection = None;
                            q.window.request_redraw();
                        } else if self.config.features.copy_on_select
                            && let Ok(g) = q.runtime.grid.lock()
                        {
                            let text = g.extract_text(start, end);
                            if !text.is_empty()
                                && let Some(cb) = &mut self.clipboard
                            {
                                let _ = cb.set_text(text);
                            }
                        }
                    }
                }
                _ => {}
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let consume = |acc: &mut f64, d: f64| -> i32 {
                    *acc += d;
                    let n = acc.trunc() as i32;
                    *acc -= n as f64;
                    n
                };
                let (_, lines) = match delta {
                    MouseScrollDelta::LineDelta(_, y) => {
                        let t = consume(&mut q.wheel_line_acc, y as f64);
                        (t, t * 3)
                    }
                    MouseScrollDelta::PixelDelta(pos) => {
                        let n = consume(&mut q.wheel_pixel_acc, pos.y / 16.0);
                        (n, n)
                    }
                };
                if lines != 0
                    && let Ok(mut g) = q.runtime.grid.lock()
                {
                    if lines > 0 {
                        g.scroll_up(lines as usize);
                    } else {
                        g.scroll_down((-lines) as usize);
                    }
                    q.window.request_redraw();
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                if !text.is_empty() {
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                }
                q.ime_preedit = if text.is_empty() {
                    None
                } else {
                    Some((text, cursor))
                };
                q.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Disabled) => {
                if q.ime_preedit.take().is_some() {
                    q.window.request_redraw();
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if !text.is_empty() {
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                }
                q.ime_preedit = None;
                if !(q.modifiers.alt_key() && self.router.macos_left_option_as_alt) {
                    let _ = q.runtime.pty.write_bytes(text.as_bytes());
                    q.window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released => {
                if q.keys_sent_to_pty.remove(&event.physical_key)
                    && let Some(core_ev) = to_core_key_event(&event, q.modifiers)
                {
                    let kitty = q
                        .runtime
                        .grid
                        .lock()
                        .ok()
                        .map(|g| g.modes.kitty_keyboard)
                        .unwrap_or(0);
                    let mut router = self.router.clone();
                    router.kitty_flags = kitty;
                    if let Some(bytes) = router.encode_vt_bytes(&core_ev) {
                        let _ = q.runtime.pty.write_bytes(&bytes);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let Some(core_ev) = to_core_key_event(&event, q.modifiers) {
                    let modes = q
                        .runtime
                        .grid
                        .lock()
                        .ok()
                        .map(|g| g.modes)
                        .unwrap_or_default();
                    let mut router = self.router.clone();
                    router.mode = InputMode::Normal;
                    router.app_cursor_keys = modes.app_cursor_keys;
                    router.kitty_flags = modes.kitty_keyboard;
                    let ctx = TabNavCtx {
                        manager: &self.manager,
                        area: q.term_rect.unwrap_or(CoreRect {
                            x: 0.0,
                            y: 0.0,
                            width: 800.0,
                            height: 400.0,
                        }),
                    };
                    match router.route(&core_ev, &ctx) {
                        InputDecision::Execute(Action::Copy) => {
                            if let Some((start, end)) = q.selection.take()
                                && start != end
                                && let Ok(g) = q.runtime.grid.lock()
                            {
                                let text = g.extract_text(start, end);
                                if !text.is_empty()
                                    && let Some(cb) = &mut self.clipboard
                                {
                                    let _ = cb.set_text(text);
                                }
                            }
                        }
                        InputDecision::Execute(Action::Paste) => {
                            if let Some(cb) = &mut self.clipboard
                                && let Ok(text) = cb.get_text()
                                && !text.is_empty()
                            {
                                let normalized = text.replace("\r\n", "\n");
                                let bracketed = q
                                    .runtime
                                    .grid
                                    .lock()
                                    .ok()
                                    .map(|mut g| {
                                        g.reset_scroll();
                                        g.bracketed_paste
                                    })
                                    .unwrap_or(false);
                                if bracketed {
                                    let mut p = Vec::with_capacity(normalized.len() + 12);
                                    p.extend_from_slice(b"\x1b[200~");
                                    p.extend_from_slice(normalized.as_bytes());
                                    p.extend_from_slice(b"\x1b[201~");
                                    let _ = q.runtime.pty.write_bytes(&p);
                                } else {
                                    let _ = q.runtime.pty.write_bytes(normalized.as_bytes());
                                }
                            }
                        }
                        InputDecision::SendToPty(bytes) => {
                            q.keys_sent_to_pty.insert(event.physical_key);
                            if let Ok(mut g) = q.runtime.grid.lock() {
                                g.reset_scroll();
                            }
                            let _ = q.runtime.pty.write_bytes(&bytes);
                        }
                        _ => {}
                    }
                    q.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                let raw_input = q.egui_state.take_egui_input(&q.window);
                let theme = self.theme;
                let pal = UiPalette::new(&theme);
                let ui_opacity = self.config.appearance.background_opacity;
                let font_size = self.config.appearance.font_size;
                let cell_extra_h = self.config.appearance.adjust_cell_height;
                let pad_x = self.config.appearance.window_padding_x;
                let pad_y = self.config.appearance.window_padding_y;
                let cursor_look = self.cursor_look();
                let quick_hotkey = self.config.keybinds.quick_terminal.trim().to_string();
                let mut computed_cell_size = q.cell_size;
                let mut computed_term_rect: Option<CoreRect> = None;
                let mut pending_resize: Option<(usize, usize)> = None;
                let mut ime_cursor_rect: Option<Rect> = None;
                let selection = q.selection;
                let ime_preedit = q.ime_preedit.clone();

                let mut full_output = q.egui_ctx.run_ui(raw_input, |ui| {
                    let accent = Color32::from_rgb(0xff, 0x9e, 0x64);
                    let win_bg = panel_color(theme.bg, ui_opacity.max(0.92));
                    egui::CentralPanel::default()
                        .frame(
                            egui::Frame::new()
                                .fill(win_bg)
                                .stroke(Stroke::new(1.5_f32, accent))
                                .inner_margin(egui::Margin::same(8)),
                        )
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("Quick Terminal")
                                        .strong()
                                        .size(13.0)
                                        .color(accent),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").clicked() {
                                            close_now = true;
                                        }
                                        if !quick_hotkey.is_empty() {
                                            ui.label(
                                                egui::RichText::new(&quick_hotkey)
                                                    .small()
                                                    .monospace()
                                                    .color(pal.muted),
                                            );
                                        }
                                    },
                                );
                            });
                            ui.separator();

                            let avail = ui.available_rect_before_wrap();
                            let term_egui_rect = Rect::from_min_size(
                                avail.min,
                                Vec2::new(avail.width().max(100.0), avail.height().max(80.0)),
                            );
                            let _ = ui.allocate_rect(term_egui_rect, egui::Sense::hover());
                            let core_rect = CoreRect {
                                x: term_egui_rect.min.x,
                                y: term_egui_rect.min.y,
                                width: term_egui_rect.width(),
                                height: term_egui_rect.height(),
                            };
                            computed_term_rect = Some(core_rect);

                            let font_id = FontId::new(font_size, FontFamily::Monospace);
                            let (char_w, row_h) = ui.fonts_mut(|f| {
                                let w = f
                                    .glyph_width(&font_id, 'M')
                                    .max(f.glyph_width(&font_id, 'W'))
                                    .max(f.glyph_width(&font_id, '0'))
                                    .max(font_size * 0.5);
                                let h =
                                    (f.row_height(&font_id).max(font_size) + cell_extra_h).ceil();
                                (w, h)
                            });
                            computed_cell_size = (char_w, row_h);

                            let target_cols = ((core_rect.width - pad_x * 2.0) / char_w)
                                .floor()
                                .max(10.0) as usize;
                            let target_rows = ((core_rect.height - pad_y * 2.0) / row_h)
                                .floor()
                                .max(4.0) as usize;
                            if (target_cols, target_rows) != q.runtime.last_size {
                                pending_resize = Some((target_cols, target_rows));
                            }

                            let painter = ui.painter().with_clip_rect(term_egui_rect);
                            let mut glyph_cells: Vec<DrawGlyphCell> = Vec::new();
                            if let Ok(g) = q.runtime.grid.lock() {
                                let snap = g.snapshot();
                                render_grid_snapshot(
                                    &painter,
                                    &snap,
                                    &core_rect,
                                    pad_x,
                                    pad_y,
                                    char_w,
                                    row_h,
                                    &font_id,
                                    true,
                                    selection.map(|(s, e)| (QUICK_PANE_ID, s, e)),
                                    &theme,
                                    cursor_look,
                                    q.hovered_link.as_ref(),
                                    &mut glyph_cells,
                                );
                                ime_cursor_rect = Some(render_ime_preedit(
                                    &painter,
                                    &snap,
                                    &core_rect,
                                    pad_x,
                                    pad_y,
                                    char_w,
                                    row_h,
                                    &font_id,
                                    &theme,
                                    ime_preedit.as_ref(),
                                ));
                            }
                            if !glyph_cells.is_empty() {
                                painter.add(egui_wgpu::Callback::new_paint_callback(
                                    term_egui_rect,
                                    TermTextCallback {
                                        font_size,
                                        row_h,
                                        cells: glyph_cells,
                                    },
                                ));
                            }
                        });
                });

                q.cell_size = computed_cell_size;
                q.term_rect = computed_term_rect;

                let mut platform_output = std::mem::take(&mut full_output.platform_output);
                if platform_output.ime.is_none() {
                    let cursor_rect = ime_cursor_rect.unwrap_or_else(|| {
                        Rect::from_min_size(Pos2::new(10.0, 10.0), Vec2::new(10.0, 20.0))
                    });
                    platform_output.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Terminal,
                        rect: cursor_rect,
                        cursor_rect,
                        should_interrupt_composition: false,
                    });
                }
                if q.hovered_link.is_some() {
                    platform_output.cursor_icon = egui::CursorIcon::PointingHand;
                }
                q.egui_state
                    .handle_platform_output(&q.window, platform_output);

                let bg_alpha = self.config.appearance.background_opacity;
                let mut bg = if q.gpu.config.alpha_mode == wgpu::CompositeAlphaMode::PostMultiplied
                {
                    bg_from_rgb(self.theme.bg, 1.0)
                } else {
                    bg_from_rgb(self.theme.bg, bg_alpha)
                };
                bg.a = bg_alpha.clamp(0.0, 1.0) as f64;
                match q.gpu.render_egui(&q.window, &q.egui_ctx, full_output, bg) {
                    RenderStatus::Ok => {}
                    RenderStatus::Reconfigure => {
                        let size = q.window.inner_size();
                        q.gpu.resize(size.width, size.height);
                    }
                }

                if let Some((cols, rows)) = pending_resize {
                    q.runtime.last_size = (cols, rows);
                    if let Ok(mut g) = q.runtime.grid.lock() {
                        g.resize(cols, rows);
                    }
                    let _ = q.runtime.pty.resize(cols as u16, rows as u16);
                    q.window.request_redraw();
                }
            }
            _ => {}
        }

        if !close_now {
            self.quick_window = Some(q);
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            // 全 OS で背景・UI パネルのみをピクセル単位透過させる（Windows は DirectComposition + patched wgpu-hal を使用）
            let is_wslg =
                cfg!(target_os = "linux") && std::env::var_os("WSL_DISTRO_NAME").is_some();
            let transparent = self.config.appearance.background_opacity < 0.999 && !is_wslg;
            let no_focus = no_focus_window_mode();
            let mut attrs = WindowAttributes::default()
                .with_title("conductty")
                .with_inner_size(winit::dpi::LogicalSize::new(
                    DEFAULT_WINDOW_WIDTH,
                    DEFAULT_WINDOW_HEIGHT,
                ))
                .with_transparent(transparent)
                .with_window_icon(load_window_icon(32));
            if no_focus {
                attrs = attrs
                    .with_active(false)
                    .with_position(winit::dpi::PhysicalPosition::new(-32000, -32000));
            }
            #[cfg(target_os = "windows")]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                if transparent {
                    attrs = attrs.with_no_redirection_bitmap(true);
                }
                if no_focus {
                    attrs = attrs.with_skip_taskbar(true);
                }
            }
            #[cfg(target_os = "macos")]
            {
                use winit::platform::macos::WindowAttributesExtMacOS;
                attrs = attrs
                    .with_titlebar_transparent(true)
                    .with_fullsize_content_view(true)
                    .with_title_hidden(true);
            }
            let window = Arc::new(
                event_loop
                    .create_window(attrs)
                    .expect("failed to create window"),
            );
            win_backdrop::apply(&window, self.config.appearance.background_opacity);

            configure_fonts(&self.egui_ctx, &self.config.appearance.font_families);
            apply_theme_visuals(&self.egui_ctx, &self.theme);
            let egui_state = egui_winit::State::new(
                self.egui_ctx.clone(),
                egui::ViewportId::ROOT,
                &window,
                Some(window.scale_factor() as f32),
                None,
                None,
            );

            self.gpu = Some(GpuState::new(
                window.clone(),
                &self.rt,
                transparent,
                &self.config.appearance.font_families,
            ));
            self.egui_state = Some(egui_state);
            window.set_ime_allowed(true);
            self.window = Some(window);

            // 初回起動時にバックグラウンドで右Drawerの各ペインをプリフェッチしておく
            if self.config.features.right_drawer {
                self.trigger_drawer_refresh_all();
            }
            self.trigger_agent_usage_refresh();
            self.start_ipc_server();
            self.sync_quick_terminal_hotkey();
            #[cfg(target_os = "macos")]
            {
                let notify_proxy = self.proxy.clone();
                notify::init(move |pane_id| {
                    let _ = notify_proxy.send_event(UserEvent::NotificationClicked(pane_id));
                });
            }
        }

        if self.config.features.multiplexer_mode {
            if self.mux_snapshots.is_empty() && self.mux_error.is_none() {
                self.ensure_mux_server_and_attach();
            }
        } else if self.panes.is_empty()
            && let Some(first_id) = self.spawn_pane()
        {
            self.manager = WorkspaceManager::new(first_id);
            // 前回セッションの Workspace 名を復元する (index 0 は Master Space 固定)
            if let Some(names) = load_saved_workspace_names() {
                for name in names.into_iter().skip(1) {
                    if let Some(pid) = self.spawn_pane() {
                        self.manager.add_workspace(name, pid);
                    }
                }
                self.manager.switch_workspace(0);
            }
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::PtyOutput => {
                self.pty_dirty
                    .store(false, std::sync::atomic::Ordering::Release);
                // ConPTY からの DSR (\x1b[6n) 等に対する応答があれば PTY へ返す
                for pane in self
                    .panes
                    .values_mut()
                    .chain(self.floating_terminal.iter_mut())
                    .chain(self.quick_window.as_mut().map(|q| &mut q.runtime))
                {
                    let replies = if let Ok(mut g) = pane.grid.lock() {
                        g.take_replies()
                    } else {
                        Vec::new()
                    };
                    for reply in replies {
                        let _ = pane.pty.write_bytes(&reply);
                    }
                }
                if let Some(q) = &self.quick_window {
                    q.window.request_redraw();
                }
                if let Some(window) = &self.window {
                    let is_minimized = window.is_minimized().unwrap_or(false);
                    if scan_agents_without_redraw(self.window_occluded, is_minimized) {
                        self.pending_occluded_redraw = true;
                        self.handle_pane_signals();
                        self.refresh_agent_states();
                        self.schedule_deferred_agent_scan();
                    } else {
                        let min_interval = if self.window_focused {
                            std::time::Duration::from_millis(16)
                        } else {
                            std::time::Duration::from_millis(100)
                        };
                        let elapsed = self.last_redraw_at.elapsed();
                        if elapsed >= min_interval {
                            self.pending_redraw_deadline = None;
                            window.request_redraw();
                        } else {
                            let deadline = self.last_redraw_at + min_interval;
                            self.pending_redraw_deadline =
                                Some(match self.pending_redraw_deadline {
                                    Some(existing) => existing.min(deadline),
                                    None => deadline,
                                });
                        }
                    }
                }
            }
            UserEvent::PaneExited(id) => {
                if id == FLOATING_PANE_ID {
                    self.floating_terminal = None;
                    self.close_floating_terminal();
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }
                if id == QUICK_PANE_ID {
                    self.close_quick_terminal();
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }
                self.cleanup_closed_pane(id);
                if !self.manager.close_pane(id) {
                    self.save_session();
                    event_loop.exit();
                    return;
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::DrawerUpdated(mut snapshot) => {
                if let Some(err) = &snapshot.last_error {
                    eprintln!("[conductty drawer error] {err}");
                }
                let effects = std::mem::take(&mut snapshot.effects);
                let enabled = self.enabled_plugins();
                let mut matched_any = false;
                for pane in &mut self.right_drawer_panes {
                    let pane_plugin_id = enabled
                        .get(pane.plugin_idx)
                        .map(|p| p.id.as_str())
                        .unwrap_or("");
                    if pane_plugin_id == snapshot.plugin_id {
                        pane.snapshot = snapshot.clone();
                        let total = pane.snapshot.total_items();
                        if total == 0 {
                            pane.selected_idx = 0;
                        } else if pane.selected_idx >= total {
                            pane.selected_idx = total - 1;
                        }
                        matched_any = true;
                    }
                }
                if !snapshot.plugin_id.is_empty() {
                    self.drawer_cache
                        .insert(snapshot.plugin_id.clone(), snapshot);
                }
                if matched_any {
                    self.apply_drawer_effects(effects);
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            UserEvent::FloatingPluginUpdated(plugin_idx, mut snapshot) => {
                if let Some(err) = &snapshot.last_error {
                    eprintln!("[conductty floating plugin error] {err}");
                }
                let effects = std::mem::take(&mut snapshot.effects);
                if self.floating_plugin_idx == Some(plugin_idx) {
                    let has_sections = !snapshot.sections.is_empty();
                    if has_sections || self.floating_plugin_snapshot.sections.is_empty() {
                        self.floating_plugin_snapshot = snapshot;
                    } else {
                        self.floating_plugin_snapshot.is_loading = false;
                        if snapshot.last_error.is_some() {
                            self.floating_plugin_snapshot.last_error = snapshot.last_error;
                        }
                    }
                    let total = filtered_floating_plugin_items(
                        &self.floating_plugin_snapshot,
                        &self.floating_plugin_query,
                    )
                    .len();
                    if total == 0 {
                        self.floating_plugin_selected_idx = 0;
                    } else if self.floating_plugin_selected_idx >= total {
                        self.floating_plugin_selected_idx = total - 1;
                    }
                }
                self.apply_drawer_effects(effects);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::ReviewDiffLoaded(snap) => {
                self.review.loading = false;
                self.review.scope = snap.scope;
                self.review.repo_root = snap.repo_root;
                self.review.branch = snap.branch;
                self.review.review_file = snap.review_file.clone();
                self.review.files = snap.files;
                self.review.state = snap.state;
                self.review.error = snap.error;
                if !self.review.selected_file.is_empty()
                    && !self
                        .review
                        .files
                        .iter()
                        .any(|f| f.path == self.review.selected_file)
                {
                    self.review.selected_file.clear();
                }
                if self.review.selected_file.is_empty()
                    && let Some(first) = self.review.files.first()
                {
                    self.review.selected_file = first.path.clone();
                }
                if let Some(rf) = &snap.review_file {
                    self.review.last_file_mtime =
                        std::fs::metadata(rf).and_then(|m| m.modified()).ok();
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                if let Some(rw) = &self.review_window {
                    rw.window.request_redraw();
                }
            }
            UserEvent::ReviewAiDone(res) => {
                if let Err(err) = res {
                    self.review.error = Some(err);
                    self.review.state.status = review::ReviewStatus::Open;
                }
                self.trigger_review_refresh();
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                if let Some(rw) = &self.review_window {
                    rw.window.request_redraw();
                }
            }
            UserEvent::AgentUsageUpdated(outcomes) => {
                let outcome_refs: Vec<(&str, ProviderUsageOutcome)> =
                    outcomes.iter().map(|(p, o)| (*p, o.clone())).collect();
                self.agent_usage = agent_usage::merge_agent_usage(&self.agent_usage, &outcome_refs);
                let any_rate_limited = outcomes.iter().any(|(_, o)| {
                    matches!(
                        o,
                        ProviderUsageOutcome::TransientError { rate_limited: true }
                    )
                });
                let any_transient_error = outcomes
                    .iter()
                    .any(|(_, o)| matches!(o, ProviderUsageOutcome::TransientError { .. }));
                if any_transient_error {
                    self.usage_consecutive_errors = self.usage_consecutive_errors.saturating_add(1);
                    self.usage_fetch_interval = agent_usage::next_usage_fetch_delay(
                        self.usage_consecutive_errors,
                        any_rate_limited,
                    );
                } else {
                    self.usage_consecutive_errors = 0;
                    self.usage_fetch_interval = agent_usage::next_usage_fetch_delay(0, false);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::MuxDelta(manager, snapshots) => {
                if let Some(mgr) = manager {
                    let alive: std::collections::HashSet<PaneId> = mgr
                        .workspaces
                        .iter()
                        .flat_map(|w| w.tabs.iter().flat_map(|t| t.all_panes()))
                        .collect();
                    self.mux_snapshots.retain(|id, _| alive.contains(id));
                    self.manager = mgr;
                }
                for (id, snap) in snapshots {
                    self.mux_snapshots.insert(id, snap);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::IpcRequest(req, reply_tx) => {
                let resp = self.handle_ipc_request(req);
                let _ = reply_tx.send(resp);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::GlobalHotKey(id) => {
                if self.registered_quick_hotkey.is_some_and(|hk| hk.id() == id) {
                    if self.quick_window.is_some() {
                        self.close_quick_terminal();
                    } else {
                        self.pending_open_quick_window = true;
                    }
                }
            }
            #[cfg(target_os = "macos")]
            UserEvent::NotificationClicked(pane_id) => {
                if let Some((ws_idx, tab_idx)) = find_pane_location(&self.manager, pane_id) {
                    self.jump_to_pane(ws_idx, tab_idx, pane_id);
                }
                if let Some(window) = &self.window {
                    focus_window_if_allowed(window);
                    window.request_redraw();
                }
            }
            UserEvent::BrowserPageLoaded { tab_id, url } => {
                let is_active = self
                    .floating_browser_mgr
                    .active_tab()
                    .is_some_and(|t| t.id == tab_id);
                if let Some(tab) = self.floating_browser_mgr.tab_by_id_mut(tab_id) {
                    if !url.is_empty() {
                        tab.url = url.clone();
                    }
                    if let Some(fb) = &tab.browser {
                        tab.can_go_back = fb.can_go_back();
                        tab.can_go_forward = fb.can_go_forward();
                        if let Some(live) = fb.current_url() {
                            tab.url = live;
                        }
                    }
                }
                if is_active && self.floating_browser_open && !self.floating_browser_url_focused {
                    self.sync_floating_browser_url_bar();
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::BrowserTitleChanged { tab_id, title } => {
                if let Some(tab) = self.floating_browser_mgr.tab_by_id_mut(tab_id) {
                    tab.title = title;
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::BrowserShortcut { tab_id, shortcut } => {
                let is_active = self
                    .floating_browser_mgr
                    .active_tab()
                    .is_some_and(|t| t.id == tab_id);
                if self.floating_browser_open && is_active {
                    self.handle_floating_browser_shortcut_from_webview(shortcut);
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.review_window.is_some()
            && self.review.state.status == review::ReviewStatus::AiWorking
            && self.review.last_poll.elapsed() >= std::time::Duration::from_millis(1200)
        {
            self.review.last_poll = std::time::Instant::now();
            if let Some(rf) = &self.review.review_file
                && let Ok(meta) = std::fs::metadata(rf)
                && let Ok(mtime) = meta.modified()
                && self.review.last_file_mtime != Some(mtime)
            {
                self.review.last_file_mtime = Some(mtime);
                self.trigger_review_refresh();
            }
        }
        if self.pending_open_review_window {
            self.pending_open_review_window = false;
            self.create_review_window(event_loop);
        }
        if self.pending_open_quick_window {
            self.pending_open_quick_window = false;
            self.create_quick_terminal_window(event_loop);
        }
        let pending = (self.pending_browser_url.take().map(|u| (u, false)))
            .or_else(|| self.pending_browser_html.take().map(|h| (h, true)));
        if let Some((content, is_html)) = pending {
            self.close_floating_browser();
            self.right_drawer_open = true;
            self.browser_error = None;
            let bounds = self.right_browser_bounds();
            if let Some(browser) = &mut self.browser {
                if is_html {
                    browser.load_html(&content);
                } else {
                    browser.load_url(&content);
                }
                if let Some(parent) = &self.window {
                    browser.sync_to_parent(parent, bounds);
                }
            } else if let Some(parent) = &self.window {
                let opened = if is_html {
                    EmbeddedBrowser::open_html(event_loop, parent, &content, bounds)
                } else {
                    EmbeddedBrowser::open(event_loop, parent, &content, bounds)
                };
                match opened {
                    Ok(b) => self.browser = Some(b),
                    Err(err) => self.browser_error = Some(err),
                }
            }
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
        if !self.pending_floating_browser_loads.is_empty() {
            let pending = std::mem::take(&mut self.pending_floating_browser_loads);
            let (_, bounds) = self.floating_browser_bounds_for_window();
            for (tab_id, url) in pending {
                let callbacks = self.browser_callbacks_for_tab(tab_id);
                let existing_browser = self
                    .floating_browser_mgr
                    .tab_by_id_mut(tab_id)
                    .and_then(|t| t.browser.as_mut())
                    .is_some();
                if existing_browser {
                    if let Some(tab) = self.floating_browser_mgr.tab_by_id_mut(tab_id)
                        && let Some(fb) = &mut tab.browser
                    {
                        if browser::is_blank_url(&url) {
                            fb.load_html("");
                        } else {
                            fb.load_url(&url);
                        }
                    }
                } else if let Some(parent) = &self.window {
                    let opened = if browser::is_blank_url(&url) {
                        EmbeddedBrowser::open_html_with_callbacks(
                            event_loop, parent, "", bounds, callbacks,
                        )
                    } else {
                        EmbeddedBrowser::open_with_callbacks(
                            event_loop, parent, &url, bounds, callbacks,
                        )
                    };
                    match opened {
                        Ok(fb) => {
                            if let Some(tab) = self.floating_browser_mgr.tab_by_id_mut(tab_id) {
                                tab.browser = Some(fb);
                            }
                        }
                        Err(err) => self.floating_browser_error = Some(err),
                    }
                }
            }
            self.sync_floating_browser_visibility();
            if !self.floating_browser_url_focused {
                self.sync_floating_browser_url_bar();
            }
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
        if let Some(deadline) = self.pending_redraw_deadline {
            if std::time::Instant::now() >= deadline {
                self.pending_redraw_deadline = None;
                if self.agent_scan_deferred {
                    self.handle_pane_signals();
                    self.refresh_agent_states();
                    self.schedule_deferred_agent_scan();
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                if let Some(next_deadline) = self.pending_redraw_deadline {
                    event_loop
                        .set_control_flow(winit::event_loop::ControlFlow::WaitUntil(next_deadline));
                } else {
                    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
                }
            } else {
                event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(deadline));
            }
        } else {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self
            .quick_window
            .as_ref()
            .is_some_and(|q| q.window.id() == id)
        {
            self.handle_quick_window_event(event);
            return;
        }
        if self
            .review_window
            .as_ref()
            .is_some_and(|rw| rw.window.id() == id)
        {
            self.handle_review_window_event(event);
            return;
        }
        if self
            .floating_browser_mgr
            .tabs
            .iter()
            .any(|t| t.browser.as_ref().is_some_and(|b| b.window_id() == id))
        {
            match &event {
                WindowEvent::CloseRequested => {
                    self.close_floating_browser();
                    return;
                }
                WindowEvent::Focused(false) => {
                    self.modifiers = ModifiersState::empty();
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                    return;
                }
                WindowEvent::ModifiersChanged(new_mods) => {
                    self.modifiers = new_mods.state();
                    return;
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                } => {
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                    return;
                }
                WindowEvent::KeyboardInput { event: key_ev, .. } => {
                    match process_double_tap_key(
                        self.router.floating_double_ctrl,
                        self.router.floating_browser_double_alt,
                        &mut self.double_ctrl_detector,
                        &mut self.double_alt_detector,
                        &key_ev.logical_key,
                        key_ev.state,
                        key_ev.repeat,
                        self.modifiers,
                        std::time::Instant::now(),
                    ) {
                        DoubleTapOutcome::Trigger(Action::ToggleFloatingBrowser) => {
                            self.close_floating_browser();
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                        DoubleTapOutcome::Trigger(Action::ToggleFloatingTerminal) => {
                            self.toggle_floating_terminal();
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                        DoubleTapOutcome::Trigger(_) | DoubleTapOutcome::Consumed => return,
                        DoubleTapOutcome::PassThrough => {}
                    }
                    if key_ev.state == ElementState::Pressed
                        && let Some(core_ev) = to_core_key_event(key_ev, self.modifiers)
                    {
                        let toggle_matched = self.router.normal_bindings.iter().any(|b| {
                            b.action == Action::ToggleFloatingBrowser && b.matches(&core_ev)
                        });
                        if toggle_matched {
                            self.close_floating_browser();
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                        } else if let Some(shortcut) = floating_browser_shortcut(&core_ev, false) {
                            self.handle_floating_browser_shortcut_from_webview(shortcut);
                        }
                    }
                    return;
                }
                _ => return,
            }
        }
        if self.browser.as_ref().is_some_and(|b| b.window_id() == id) {
            let should_close = matches!(event, WindowEvent::CloseRequested)
                || matches!(
                    &event,
                    WindowEvent::KeyboardInput { event: key_ev, .. }
                        if key_ev.state == ElementState::Pressed
                            && matches!(key_ev.logical_key, Key::Named(NamedKey::Escape))
                );
            if should_close {
                self.browser = None;
                if let Some(window) = &self.window {
                    focus_window_if_allowed(window);
                    window.request_redraw();
                }
            }
            return;
        }

        let is_text_editing = self.renaming_workspace_idx.is_some()
            || self.rename_modal.is_some()
            || self.floating_browser_url_focused
            || self
                .right_drawer_panes
                .iter()
                .any(|p| p.input_action.is_some());
        if let (Some(window), Some(egui_state)) = (&self.window, &mut self.egui_state)
            && should_forward_event_to_egui(is_text_editing, &event)
        {
            let response = egui_state.on_window_event(window, &event);
            // egui_winit は RedrawRequested 自体にも repaint: true を返すため、ここで再要求すると
            // 描画ごとに次の描画が積まれ無限ループになる (表示中は 60fps、最小化中はビジーループ)
            if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
                window.request_redraw();
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                self.save_session();
                event_loop.exit();
            }
            WindowEvent::Focused(focused) => {
                self.window_focused = focused;
                if !focused && self.floating_terminal_open {
                    self.close_floating_terminal();
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                self.sync_focus_events();
                if !focused {
                    self.clear_hover_state();
                    self.modifiers = ModifiersState::empty();
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                } else if self.pending_occluded_redraw && !self.window_occluded {
                    self.pending_occluded_redraw = false;
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::Occluded(occluded) => {
                self.window_occluded = occluded;
                if !occluded && self.pending_occluded_redraw {
                    self.pending_occluded_redraw = false;
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::Resized(size) => {
                self.last_terminal_area = None;
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
                self.sync_browser_window();
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::Moved(_) => {
                self.sync_browser_window();
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
                self.update_hovered_link();
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor_in_window = true;
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_in_window = false;
                self.clear_hover_state();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_in_window = true;
                if let Some(window) = &self.window {
                    let scale = window.scale_factor() as f32;
                    self.cursor_pos =
                        Pos2::new(position.x as f32 / scale, position.y as f32 / scale);
                }
                self.update_hovered_link();
                if !self.mouse_sel.selecting {
                    let button = self.mouse_button_down.unwrap_or(CoreMouseButton::None);
                    self.report_mouse(MouseAction::Motion, button);
                }
                if self.mouse_sel.selecting
                    && self.mouse_sel.drag(self.hit_test_cell(self.cursor_pos))
                    && let Some(window) = &self.window
                {
                    window.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Pressed {
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                }
                let in_floating_browser = self.floating_browser_open
                    && rect_contains_pos(
                        self.floating_browser_bounds_for_window().0,
                        self.cursor_pos,
                    );
                let modal_open = self.palette_open
                    || self.go_to_open
                    || self.keybind_hints_open
                    || self.floating_plugin_idx.is_some()
                    || self.rename_modal.is_some();
                if self.mouse_sel.blocks(in_floating_browser, modal_open) {
                    return;
                }
                if state == ElementState::Pressed
                    && self.floating_terminal_open
                    && self.floating_terminal_rect.is_some_and(|r| {
                        self.cursor_pos.x < r.x
                            || self.cursor_pos.x > r.x + r.width
                            || self.cursor_pos.y < r.y
                            || self.cursor_pos.y > r.y + r.height
                    })
                {
                    self.close_floating_terminal();
                    self.sync_focus_events();
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }
                // Cmd（Mac 以外は Ctrl）+クリックでリンクを開く（Shift なしなら内蔵ブラウザ、ありなら外部ブラウザ）。マウスの報告や選択より先に見る
                if (button, state) == (MouseButton::Left, ElementState::Pressed)
                    && let Some((_, link)) = self.hovered_link.clone()
                {
                    self.open_terminal_link(link.url, self.modifiers.shift_key());
                    return;
                }
                let core_button = match button {
                    MouseButton::Left => Some(CoreMouseButton::Left),
                    MouseButton::Middle => Some(CoreMouseButton::Middle),
                    MouseButton::Right => Some(CoreMouseButton::Right),
                    _ => None,
                };
                let action = match state {
                    ElementState::Pressed => MouseAction::Press,
                    ElementState::Released => MouseAction::Release,
                };
                // ドラッグで選択している途中に報告が始まっても、選択は最後まで続ける
                if !self.mouse_sel.selecting
                    && let Some(core_button) = core_button
                    && self.report_mouse(action, core_button)
                {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }
                match (button, state) {
                    (MouseButton::Left, ElementState::Pressed) => {
                        let hit = self.hit_test_cell(self.cursor_pos);
                        if let Some(pane_id) = self.mouse_sel.press(hit) {
                            self.focus_pane(pane_id);
                            if let Some(window) = &self.window {
                                // WebView2 子ウィンドウにフォーカスが移っていた場合に親端末へ戻す
                                focus_window_if_allowed(window);
                                window.request_redraw();
                            }
                        }
                    }
                    (MouseButton::Left, ElementState::Released) => match self.mouse_sel.release() {
                        SelectionRelease::Idle => {}
                        SelectionRelease::Cleared => {
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                        }
                        SelectionRelease::Finished(_) => {
                            if self.config.features.copy_on_select {
                                self.copy_selection();
                            }
                        }
                    },
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.go_to_open
                    || self.palette_open
                    || self.keybind_hints_open
                    || self.floating_plugin_idx.is_some()
                {
                    return;
                }
                let area = if self.floating_terminal_open {
                    self.floating_terminal_terminal_rect
                        .unwrap_or_else(|| self.terminal_area())
                } else {
                    self.terminal_area()
                };
                if self.cursor_pos.x >= area.x
                    && self.cursor_pos.x < area.x + area.width
                    && self.cursor_pos.y >= area.y
                    && self.cursor_pos.y < area.y + area.height
                {
                    let consume = |acc: &mut f64, d: f64| -> i32 {
                        *acc += d;
                        let n = acc.trunc() as i32;
                        *acc -= n as f64;
                        n
                    };
                    let (ticks, lines) = match delta {
                        MouseScrollDelta::LineDelta(_, y) => {
                            let t = consume(&mut self.wheel_line_acc, y as f64);
                            (t, t * 3)
                        }
                        MouseScrollDelta::PixelDelta(pos) => {
                            let n = consume(&mut self.wheel_pixel_acc, pos.y / 16.0);
                            (n, n)
                        }
                    };
                    let hovered = self.hit_test_cell(self.cursor_pos).map(|(id, _, _)| id);
                    let modes = hovered.map(|id| self.pane_modes(id)).unwrap_or_default();
                    let wheel = if ticks > 0 {
                        CoreMouseButton::WheelUp
                    } else {
                        CoreMouseButton::WheelDown
                    };
                    if ticks != 0
                        && modes.mouse_tracking != MouseTracking::Off
                        && !self.modifiers.shift_key()
                    {
                        for _ in 0..ticks.unsigned_abs() {
                            self.report_mouse(MouseAction::Press, wheel);
                        }
                    } else if let Some(pane_id) = hovered
                        && lines != 0
                        && modes.alt_screen
                        && modes.alt_scroll
                    {
                        // 代替画面ではスクロールバックが無いので、ホイールを矢印キーとして送る (?1007)
                        let key = match (lines > 0, modes.app_cursor_keys) {
                            (true, false) => b"\x1b[A",
                            (false, false) => b"\x1b[B",
                            (true, true) => b"\x1bOA",
                            (false, true) => b"\x1bOB",
                        };
                        self.write_pane_bytes(pane_id, key.repeat(lines.unsigned_abs() as usize));
                    } else if lines != 0 {
                        let target = hovered.unwrap_or_else(|| self.active_target_pane());
                        if let Some(pane) = self.overlay_runtime(target)
                            && let Ok(mut g) = pane.grid.lock()
                        {
                            if lines > 0 {
                                g.scroll_up(lines as usize);
                            } else {
                                g.scroll_down((-lines) as usize);
                            }
                        } else if self.config.features.multiplexer_mode {
                            self.send_mux_action(MuxRequest::ScrollPane {
                                pane_id: target,
                                delta: lines as isize,
                            });
                        } else if let Some(pane) = self.panes.get(&target)
                            && let Ok(mut g) = pane.grid.lock()
                        {
                            if lines > 0 {
                                g.scroll_up(lines as usize);
                            } else {
                                g.scroll_down((-lines) as usize);
                            }
                        }
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                if !text.is_empty() {
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                }
                if self.renaming_workspace_idx.is_some()
                    || self.rename_modal.is_some()
                    || self
                        .right_drawer_panes
                        .iter()
                        .any(|p| p.input_action.is_some())
                {
                    self.ui_ime_composing = !text.is_empty();
                    self.ime_preedit = None;
                    return;
                }
                if self.router.mode == InputMode::Normal
                    && !self.pane_mode_active
                    && !self.go_to_open
                    && !self.palette_open
                {
                    if text.is_empty() {
                        self.ime_preedit = None;
                    } else {
                        self.ime_preedit = Some((text, cursor));
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::Ime(Ime::Disabled) => {
                self.ui_ime_composing = false;
                if self.ime_preedit.take().is_some()
                    && let Some(window) = &self.window
                {
                    window.request_redraw();
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if !text.is_empty() {
                    self.double_ctrl_detector.on_other_input();
                    self.double_alt_detector.on_other_input();
                }
                self.ime_preedit = None;
                if self.renaming_workspace_idx.is_some()
                    || self.rename_modal.is_some()
                    || self
                        .right_drawer_panes
                        .iter()
                        .any(|p| p.input_action.is_some())
                {
                    self.ui_ime_composing = false;
                    self.last_ui_ime_commit = Some(std::time::Instant::now());
                    return;
                }
                if self.suppress_next_ime_commit {
                    self.suppress_next_ime_commit = false;
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }
                if self.modifiers.alt_key() && self.router.macos_left_option_as_alt {
                    return;
                }
                if self.renaming_workspace_idx.is_some()
                    || self.rename_modal.is_some()
                    || self
                        .right_drawer_panes
                        .iter()
                        .any(|p| p.input_action.is_some())
                {
                    return;
                }
                if self.floating_plugin_idx.is_some() {
                    if self.floating_plugin_filtering {
                        self.floating_plugin_query.push_str(&text);
                        self.floating_plugin_selected_idx = 0;
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                } else if self.palette_open {
                    self.palette_query.push_str(&text);
                    self.palette_selected_idx = 0;
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                } else if self.go_to_open {
                    if self.go_to_filtering {
                        self.go_to_query.push_str(&text);
                        self.go_to_selected_idx = 0;
                        self.go_to_scroll_pending = true;
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                } else if self.router.mode == InputMode::Normal && !self.pane_mode_active {
                    let focused = self.active_target_pane();
                    if let Some(pane) = self.overlay_runtime_mut(focused) {
                        let _ = pane.pty.write_bytes(text.as_bytes());
                    } else if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::WriteBytes {
                            pane_id: focused,
                            bytes: text.into_bytes(),
                        });
                    } else if let Some(pane) = self.panes.get_mut(&focused) {
                        let _ = pane.pty.write_bytes(text.as_bytes());
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            // キティのキーボードプロトコルで離したことを求められていれば送る。押したことを PTY に送ったキーだけ
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released => {
                match process_double_tap_key(
                    self.router.floating_double_ctrl,
                    self.router.floating_browser_double_alt,
                    &mut self.double_ctrl_detector,
                    &mut self.double_alt_detector,
                    &event.logical_key,
                    event.state,
                    event.repeat,
                    self.modifiers,
                    std::time::Instant::now(),
                ) {
                    DoubleTapOutcome::Trigger(action) => {
                        self.handle_action(action);
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                        return;
                    }
                    DoubleTapOutcome::Consumed => return,
                    DoubleTapOutcome::PassThrough => {}
                }
                if self.keys_sent_to_pty.remove(&event.physical_key)
                    && let Some(core_ev) = to_core_key_event(&event, self.modifiers)
                {
                    let focused = self.active_target_pane();
                    self.router.kitty_flags = self.pane_modes(focused).kitty_keyboard;
                    if let Some(bytes) = self.router.encode_vt_bytes(&core_ev) {
                        self.write_pane_bytes(focused, bytes);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match process_double_tap_key(
                    self.router.floating_double_ctrl,
                    self.router.floating_browser_double_alt,
                    &mut self.double_ctrl_detector,
                    &mut self.double_alt_detector,
                    &event.logical_key,
                    event.state,
                    event.repeat,
                    self.modifiers,
                    std::time::Instant::now(),
                ) {
                    DoubleTapOutcome::Trigger(action) => {
                        self.handle_action(action);
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                        return;
                    }
                    DoubleTapOutcome::Consumed => return,
                    DoubleTapOutcome::PassThrough => {}
                }
                if self.floating_browser_open && !self.palette_open {
                    if let Some(core_ev) = to_core_key_event(&event, self.modifiers) {
                        let toggle_matched = self.router.normal_bindings.iter().any(|b| {
                            b.action == Action::ToggleFloatingBrowser && b.matches(&core_ev)
                        });
                        if toggle_matched {
                            self.close_floating_browser();
                            return;
                        }
                        if let Some(shortcut) =
                            floating_browser_shortcut(&core_ev, self.floating_browser_url_focused)
                        {
                            self.handle_floating_browser_shortcut(shortcut);
                            return;
                        }
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }
                // Workspace 名のリネームや右 Drawer / フローティングブラウザのテキスト入力中は egui TextEdit にキー入力を委ねる
                if self.renaming_workspace_idx.is_some()
                    || self.rename_modal.is_some()
                    || self.floating_browser_url_focused
                    || self
                        .right_drawer_panes
                        .iter()
                        .any(|p| p.input_action.is_some())
                {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }

                if self.palette_open {
                    let items = filter_palette(palette_items(&self.manager), &self.palette_query);
                    let core_ev = to_core_key_event(&event, self.modifiers);
                    let toggle = core_ev.as_ref().is_some_and(|ev| {
                        self.router
                            .normal_bindings
                            .iter()
                            .any(|b| b.action == Action::OpenCommandPalette && b.matches(ev))
                    });
                    let len = items.len().max(1);
                    // 矢印・Enter・Esc は go_to の設定によらず効かせ、Ctrl+N/P などの追加分は go_to の設定に従う
                    let command = match &event.logical_key {
                        Key::Named(NamedKey::ArrowDown) => Some(GoToCommand::Next),
                        Key::Named(NamedKey::ArrowUp) => Some(GoToCommand::Prev),
                        Key::Named(NamedKey::Enter) => Some(GoToCommand::Select),
                        Key::Named(NamedKey::Escape) => Some(GoToCommand::Close),
                        _ => core_ev
                            .as_ref()
                            .and_then(|ev| self.router.route_go_to(ev, true)),
                    };
                    match command {
                        _ if toggle => self.palette_open = false,
                        Some(GoToCommand::Next) => {
                            self.palette_selected_idx = (self.palette_selected_idx + 1) % len;
                        }
                        Some(GoToCommand::Prev) => {
                            self.palette_selected_idx = (self.palette_selected_idx + len - 1) % len;
                        }
                        Some(GoToCommand::Select) => match items.get(self.palette_selected_idx) {
                            Some(item) => self.run_palette_command(item.command.clone()),
                            None => self.palette_open = false,
                        },
                        Some(GoToCommand::Close) => self.palette_open = false,
                        Some(GoToCommand::StartFilter) => {}
                        None => {
                            let typing = !self.modifiers.control_key()
                                && !self.modifiers.alt_key()
                                && !self.modifiers.super_key();
                            match &event.logical_key {
                                Key::Named(NamedKey::Backspace) => {
                                    self.palette_query.pop();
                                    self.palette_selected_idx = 0;
                                }
                                Key::Named(NamedKey::Space) if typing => {
                                    self.palette_query.push(' ');
                                    self.palette_selected_idx = 0;
                                }
                                Key::Character(s) if typing => {
                                    self.palette_query.push_str(s.as_str());
                                    self.palette_selected_idx = 0;
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }

                if let Some(fp_idx) = self.floating_plugin_idx {
                    let items = filtered_floating_plugin_items(
                        &self.floating_plugin_snapshot,
                        &self.floating_plugin_query,
                    );
                    let core_ev = to_core_key_event(&event, self.modifiers);
                    if let Some(cmd) = core_ev
                        .as_ref()
                        .and_then(|ev| self.router.route_go_to(ev, self.floating_plugin_filtering))
                    {
                        match cmd {
                            GoToCommand::Next => {
                                if !items.is_empty() {
                                    self.floating_plugin_selected_idx =
                                        (self.floating_plugin_selected_idx + 1) % items.len();
                                }
                            }
                            GoToCommand::Prev => {
                                if !items.is_empty() {
                                    self.floating_plugin_selected_idx =
                                        if self.floating_plugin_selected_idx == 0 {
                                            items.len() - 1
                                        } else {
                                            self.floating_plugin_selected_idx - 1
                                        };
                                }
                            }
                            GoToCommand::Select => {
                                if let Some((_, item)) =
                                    items.get(self.floating_plugin_selected_idx)
                                {
                                    self.activate_floating_plugin_item(fp_idx, item.clone());
                                } else {
                                    self.floating_plugin_idx = None;
                                }
                                self.floating_plugin_filtering = false;
                            }
                            GoToCommand::Close => {
                                if self.floating_plugin_filtering {
                                    self.floating_plugin_filtering = false;
                                } else {
                                    self.floating_plugin_idx = None;
                                }
                            }
                            GoToCommand::StartFilter => {
                                self.floating_plugin_filtering = true;
                            }
                        }
                    } else if self.floating_plugin_filtering {
                        let ctrl = self.modifiers.control_key();
                        match &event.logical_key {
                            Key::Named(NamedKey::Backspace) => {
                                self.floating_plugin_query.pop();
                                self.floating_plugin_selected_idx = 0;
                            }
                            Key::Named(NamedKey::Space) if !ctrl && !self.modifiers.alt_key() => {
                                self.floating_plugin_query.push(' ');
                                self.floating_plugin_selected_idx = 0;
                            }
                            Key::Character(s)
                                if !ctrl
                                    && !self.modifiers.alt_key()
                                    && !self.modifiers.super_key() =>
                            {
                                self.floating_plugin_query.push_str(s.as_str());
                                self.floating_plugin_selected_idx = 0;
                            }
                            _ => {}
                        }
                    } else if matches!(
                        &event.logical_key,
                        Key::Character(s) if s.as_str().eq_ignore_ascii_case("r")
                    ) && !self.modifiers.control_key()
                        && !self.modifiers.alt_key()
                        && !self.modifiers.super_key()
                    {
                        self.trigger_floating_plugin_fetch(fp_idx);
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                } else if self.go_to_open {
                    let items = filtered_go_to_items(&self.manager, &self.go_to_query);
                    let core_ev = to_core_key_event(&event, self.modifiers);
                    self.go_to_scroll_pending = true;
                    if let Some(cmd) = core_ev
                        .as_ref()
                        .and_then(|ev| self.router.route_go_to(ev, self.go_to_filtering))
                    {
                        match cmd {
                            GoToCommand::Next => {
                                if !items.is_empty() {
                                    self.go_to_selected_idx =
                                        (self.go_to_selected_idx + 1) % items.len();
                                }
                            }
                            GoToCommand::Prev => {
                                if !items.is_empty() {
                                    self.go_to_selected_idx = if self.go_to_selected_idx == 0 {
                                        items.len() - 1
                                    } else {
                                        self.go_to_selected_idx - 1
                                    };
                                }
                            }
                            GoToCommand::Select => {
                                if let Some(item) = items.get(self.go_to_selected_idx) {
                                    self.jump_to_go_to_item(item);
                                } else {
                                    self.go_to_open = false;
                                }
                                self.go_to_filtering = false;
                            }
                            GoToCommand::Close => {
                                if self.go_to_filtering {
                                    self.go_to_filtering = false;
                                } else {
                                    self.go_to_open = false;
                                }
                            }
                            GoToCommand::StartFilter => {
                                self.go_to_filtering = true;
                            }
                        }
                    } else if self.go_to_filtering {
                        let ctrl = self.modifiers.control_key();
                        match &event.logical_key {
                            Key::Named(NamedKey::Backspace) => {
                                self.go_to_query.pop();
                                self.go_to_selected_idx = 0;
                            }
                            Key::Named(NamedKey::Space) if !ctrl && !self.modifiers.alt_key() => {
                                self.go_to_query.push(' ');
                                self.go_to_selected_idx = 0;
                            }
                            Key::Character(s)
                                if !ctrl
                                    && !self.modifiers.alt_key()
                                    && !self.modifiers.super_key() =>
                            {
                                self.go_to_query.push_str(s.as_str());
                                self.go_to_selected_idx = 0;
                            }
                            _ => {}
                        }
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }

                if self.keybind_hints_open {
                    let ctrl = self.modifiers.control_key();
                    match &event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.keybind_hints_open = false;
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            self.keybind_hints_scroll_offset = (self.keybind_hints_scroll_offset
                                + 28.0)
                                .min(self.keybind_hints_max_scroll);
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            self.keybind_hints_scroll_offset =
                                (self.keybind_hints_scroll_offset - 28.0).max(0.0);
                        }
                        Key::Character(s) if s == "q" || s == "Q" || s == "?" => {
                            self.keybind_hints_open = false;
                        }
                        Key::Character(s)
                            if (s == "j" && !ctrl)
                                || (ctrl
                                    && (s.eq_ignore_ascii_case("j")
                                        || s.eq_ignore_ascii_case("n"))) =>
                        {
                            self.keybind_hints_scroll_offset = (self.keybind_hints_scroll_offset
                                + 28.0)
                                .min(self.keybind_hints_max_scroll);
                        }
                        Key::Character(s)
                            if (s == "k" && !ctrl)
                                || (ctrl
                                    && (s.eq_ignore_ascii_case("k")
                                        || s.eq_ignore_ascii_case("p"))) =>
                        {
                            self.keybind_hints_scroll_offset =
                                (self.keybind_hints_scroll_offset - 28.0).max(0.0);
                        }
                        Key::Character(s) if s == "g" && !ctrl => {
                            self.keybind_hints_scroll_offset = 0.0;
                        }
                        Key::Character(s) if s == "G" && !ctrl => {
                            self.keybind_hints_scroll_offset = self.keybind_hints_max_scroll;
                        }
                        _ => {}
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                    return;
                }

                if self.pane_mode_active {
                    // 入力した数字はバッジと同じワークスペース内の表示番号
                    if let Key::Character(s) = &event.logical_key
                        && let Ok(num) = s.parse::<usize>()
                        && let Some(pane_id) = num.checked_sub(1).and_then(|i| {
                            self.manager.active_workspace().all_panes().get(i).copied()
                        })
                        && let Some((ws_idx, tab_idx)) = find_pane_location(&self.manager, pane_id)
                    {
                        let exists = if self.config.features.multiplexer_mode {
                            self.mux_snapshots.contains_key(&pane_id)
                        } else {
                            self.panes.contains_key(&pane_id)
                        };
                        if exists {
                            self.jump_to_pane(ws_idx, tab_idx, pane_id);
                            self.pane_mode_active = false;
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                    }
                    if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                        self.pane_mode_active = false;
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                        return;
                    }
                }

                if let Some(core_ev) = to_core_key_event(&event, self.modifiers) {
                    let target_pane = self.active_target_pane();
                    let modes = self.pane_modes(target_pane);
                    self.router.app_cursor_keys = modes.app_cursor_keys;
                    self.router.kitty_flags = modes.kitty_keyboard;
                    let area = self.terminal_area();
                    let decision = {
                        let ctx = TabNavCtx {
                            manager: &self.manager,
                            area,
                        };
                        self.router.route(&core_ev, &ctx)
                    };

                    match decision {
                        InputDecision::SendToPty(bytes) => {
                            self.cursor_blink_epoch = std::time::Instant::now();
                            self.keys_sent_to_pty.insert(event.physical_key);
                            self.suppress_next_ime_commit = false;
                            let focused = target_pane;
                            if let Some(pane) = self.overlay_runtime_mut(focused) {
                                if let Ok(mut g) = pane.grid.lock() {
                                    g.reset_scroll();
                                }
                                let _ = pane.pty.write_bytes(&bytes);
                            } else if self.config.features.multiplexer_mode {
                                let mux_addr = mux_server_addr();
                                let _ = self.rt.block_on(send_request(
                                    &mux_addr,
                                    &MuxRequest::ResetScroll { pane_id: focused },
                                ));
                                let _ = self.rt.block_on(send_request(
                                    &mux_addr,
                                    &MuxRequest::WriteBytes {
                                        pane_id: focused,
                                        bytes,
                                    },
                                ));
                            } else if let Some(pane) = self.panes.get_mut(&focused) {
                                if let Ok(mut g) = pane.grid.lock() {
                                    g.reset_scroll();
                                }
                                let _ = pane.pty.write_bytes(&bytes);
                            }
                        }
                        // 長押しのキーリピートでプラグインを多重起動しない
                        InputDecision::Execute(Action::DrawerRefresh) if event.repeat => {
                            self.suppress_next_ime_commit = true;
                        }
                        InputDecision::Execute(action) => {
                            self.suppress_next_ime_commit = true;
                            self.handle_action(action);
                        }
                        InputDecision::Ignore => {
                            self.suppress_next_ime_commit = false;
                        }
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                // ペインのフォーカスはいろいろな操作で変わるので、描くたびに知らせる必要があるか確かめる
                self.sync_focus_events();
                self.apply_clipboard_writes();
                self.handle_pane_signals();
                // ウィンドウが隠れていても別タブ・別ワークスペース・他アプリ作業中の通知を止めない
                self.refresh_agent_states();
                let title = self
                    .manager
                    .active_tab()
                    .name
                    .clone()
                    .or_else(|| {
                        self.pane_title_and_cwd(self.manager.active_tab().focused_pane)
                            .0
                    })
                    .unwrap_or_else(|| "conductty".to_string());
                if title != self.window_title {
                    if let Some(window) = &self.window {
                        window.set_title(&title);
                    }
                    self.window_title = title;
                }
                let is_minimized = self
                    .window
                    .as_ref()
                    .and_then(|w| w.is_minimized())
                    .unwrap_or(false);
                if self.window_occluded || is_minimized {
                    self.pending_occluded_redraw = true;
                    self.schedule_deferred_agent_scan();
                    return;
                }
                self.last_redraw_at = std::time::Instant::now();
                self.pending_redraw_deadline = None;
                self.pending_occluded_redraw = false;
                let cursor_look = self.cursor_look();
                let hovered_link = self.hovered_link.clone();
                let area = self.terminal_area();
                let pane_move_mode = self.router.mode == InputMode::PaneMove;
                let pane_resize_mode = self.router.mode == InputMode::PaneResize;
                let prefix_mode = self.router.mode == InputMode::Prefix;
                let zoomed = self.manager.active_tab().zoomed;
                let pane_mode_active = self.pane_mode_active;
                let go_to_open = self.go_to_open;
                let keybind_hints_open = self.keybind_hints_open;
                let floating_terminal_open =
                    self.floating_terminal_open && self.floating_terminal.is_some();
                let mut floating_close_requested = false;
                let mut floating_window_rect: Option<CoreRect> = None;
                let mut floating_term_rect: Option<CoreRect> = None;
                let mut floating_resize: Option<(usize, usize)> = None;
                let floating_hotkey_label =
                    self.config.keybinds.floating_terminal.trim().to_string();
                let floating_browser_open = self.floating_browser_open;
                let floating_browser_pos = self.config.features.floating_browser_position;
                let floating_browser_error = self.floating_browser_error.clone();
                if floating_browser_open
                    && !self.floating_browser_url_focused
                    && let Some(live_url) = self
                        .floating_browser_mgr
                        .active_tab()
                        .and_then(|t| t.browser.as_ref().and_then(|fb| fb.current_url()))
                {
                    let display = if browser::is_blank_url(&live_url) {
                        String::new()
                    } else {
                        live_url
                    };
                    if display != self.floating_browser_last_url {
                        self.floating_browser_last_url = display.clone();
                        self.floating_browser_url_input = display;
                    }
                }
                let fb_tabs: Vec<(String, bool)> = self
                    .floating_browser_mgr
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(idx, t)| {
                        (
                            tab_display_title(&t.title, &t.url, 20),
                            idx == self.floating_browser_mgr.active_idx,
                        )
                    })
                    .collect();
                let (fb_can_go_back, fb_can_go_forward) = self
                    .floating_browser_mgr
                    .active_tab()
                    .map(|t| {
                        t.browser
                            .as_ref()
                            .map(|b| (b.can_go_back(), b.can_go_forward()))
                            .unwrap_or((t.can_go_back, t.can_go_forward))
                    })
                    .unwrap_or((false, false));
                let fb_request_url_focus =
                    std::mem::take(&mut self.floating_browser_request_url_focus);
                let fb_clear_url_focus = std::mem::take(&mut self.floating_browser_clear_url_focus);
                let mut fb_url_input = self.floating_browser_url_input.clone();
                let mut fb_url_focused = false;
                let mut fb_back = false;
                let mut fb_forward = false;
                let mut fb_reload = false;
                let mut fb_navigate_url: Option<String> = None;
                let mut fb_open_external: Option<String> = None;
                let mut fb_close_requested = false;
                let mut fb_switch_tab: Option<usize> = None;
                let mut fb_close_tab: Option<usize> = None;
                let mut fb_new_tab = false;
                let copy_toast = self.copy_toast.clone();
                let mut hints_scroll_offset = self.keybind_hints_scroll_offset;
                let mut hints_max_scroll = self.keybind_hints_max_scroll;
                let kb_snapshot = if keybind_hints_open {
                    Some(self.config.keybinds.clone())
                } else {
                    None
                };
                let go_to_filtering = self.go_to_filtering;
                let go_to_query = self.go_to_query.clone();
                let go_to_items = if go_to_open {
                    filtered_go_to_items(&self.manager, &go_to_query)
                } else {
                    Vec::new()
                };
                let go_to_selected_idx = if go_to_items.is_empty() {
                    0
                } else {
                    self.go_to_selected_idx.min(go_to_items.len() - 1)
                };
                let go_to_scroll_to_selected = std::mem::take(&mut self.go_to_scroll_pending);
                let mut go_to_click_target: Option<GoToItem> = None;
                let palette_open = self.palette_open;
                let palette_query = self.palette_query.clone();
                let palette_view = if palette_open {
                    filter_palette(palette_items(&self.manager), &palette_query)
                } else {
                    Vec::new()
                };
                let palette_selected_idx = self
                    .palette_selected_idx
                    .min(palette_view.len().saturating_sub(1));
                let mut palette_click: Option<PaletteCommand> = None;
                let prev_go_to_hover = self.hovered_go_to_preview;
                let mut hovered_go_to_preview: Option<(usize, Option<usize>)> = None;
                let hover_allowed =
                    hover_preview_allowed(self.cursor_in_window, self.window_focused);
                let go_to_selected_target = go_to_items
                    .get(go_to_selected_idx)
                    .map(|it| (it.ws_idx, Some(it.tab_idx)));
                let floating_plugin_idx = self.floating_plugin_idx;
                let floating_plugin_filtering = self.floating_plugin_filtering;
                let floating_plugin_query = self.floating_plugin_query.clone();
                let floating_plugin_title = if let Some(idx) = floating_plugin_idx {
                    if !self.floating_plugin_snapshot.title.is_empty() {
                        self.floating_plugin_snapshot.title.clone()
                    } else {
                        self.config
                            .plugins
                            .get(idx)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| "Plugin".to_string())
                    }
                } else {
                    String::new()
                };
                let floating_plugin_loading = self.floating_plugin_snapshot.is_loading;
                let floating_plugin_error = self.floating_plugin_snapshot.last_error.clone();
                let floating_plugin_items = if floating_plugin_idx.is_some() {
                    filtered_floating_plugin_items(
                        &self.floating_plugin_snapshot,
                        &floating_plugin_query,
                    )
                } else {
                    Vec::new()
                };
                let floating_plugin_selected_idx = if floating_plugin_items.is_empty() {
                    0
                } else {
                    self.floating_plugin_selected_idx
                        .min(floating_plugin_items.len() - 1)
                };
                let mut floating_plugin_click_target: Option<DrawerItem> = None;
                let mut floating_plugin_refresh_requested = false;
                let mut floating_plugin_close_requested = false;
                let left_drawer_mode = self.left_drawer_mode;
                let left_drawer_selecting = self.router.mode == InputMode::LeftDrawer;
                let left_selected = self.left_drawer_selected_idx;
                let active_ws_idx = self.manager.active_workspace;
                let active_tab_idx = self.manager.active_workspace().active_tab;
                let active_tabs: Vec<(u64, String, Option<AgentStatus>)> =
                    self.manager
                        .active_workspace()
                        .tabs
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            (
                                t.id,
                                {
                                    let label = t
                                        .name
                                        .clone()
                                        .or_else(|| self.pane_title_and_cwd(t.focused_pane).0)
                                        .unwrap_or_else(|| format!("Tab {}", i + 1));
                                    // ベルが鳴って、まだ見ていないペインがあるタブ
                                    if t.all_panes().iter().any(|p| self.bell_pending.contains(p)) {
                                        format!("🔔 {label}")
                                    } else {
                                        label
                                    }
                                },
                                if self.config.features.tab_agent_badges {
                                    tab_agent_badge(t.all_panes().iter().filter_map(|p| {
                                        self.agent_states.get(p).map(|st| st.status)
                                    }))
                                } else {
                                    None
                                },
                            )
                        })
                        .collect();
                #[allow(clippy::type_complexity)]
                let ws_summaries: Vec<(
                    String,
                    usize,
                    usize,
                    usize,
                    Vec<Option<String>>,
                )> = self
                    .manager
                    .workspaces
                    .iter()
                    .map(|ws| {
                        (
                            ws.name.clone(),
                            ws.tabs.len(),
                            ws.active_tab,
                            ws.pane_count(),
                            ws.tabs.iter().map(|t| t.name.clone()).collect(),
                        )
                    })
                    .collect();
                let mut agent_entries: Vec<(usize, String, usize, PaneId, bool, PaneAgentState)> =
                    Vec::new();
                for (ws_idx, ws) in self.manager.workspaces.iter().enumerate() {
                    for (tab_idx, tab) in ws.tabs.iter().enumerate() {
                        for pane_id in tab.all_panes() {
                            if let Some(st) = self.agent_states.get(&pane_id) {
                                let is_focused = ws_idx == active_ws_idx
                                    && tab_idx == ws.active_tab
                                    && pane_id == tab.focused_pane;
                                agent_entries.push((
                                    ws_idx,
                                    ws.name.clone(),
                                    tab_idx,
                                    pane_id,
                                    is_focused,
                                    st.clone(),
                                ));
                            }
                        }
                    }
                }
                let has_ask_agent = agent_entries
                    .iter()
                    .any(|(_, _, _, _, _, st)| st.status == AgentStatus::Ask);
                let mut jump_agent_target: Option<(usize, usize, PaneId)> = None;
                if left_drawer_mode == LeftDrawerMode::Always
                    && self
                        .last_usage_fetch
                        .is_none_or(|t| t.elapsed() >= self.usage_fetch_interval)
                {
                    self.trigger_agent_usage_refresh();
                }
                let agent_usage = self.agent_usage.clone();
                let mut refresh_usage_requested = false;
                let right_drawer_open = self.right_drawer_open;
                let enabled_plugins = if right_drawer_open {
                    self.enabled_plugins()
                } else {
                    Vec::new()
                };
                let mut drawer_panes = if right_drawer_open {
                    self.right_drawer_panes.clone()
                } else {
                    Vec::new()
                };
                for pane in &mut self.right_drawer_panes {
                    pane.scroll_to_selected = false;
                }
                let mut drawer_ratios = self.right_drawer_ratios.clone();
                let mut focused_drawer_pane = self.focused_drawer_pane;
                let mut drawer_zoomed = self.drawer_zoomed;

                let (Some(window), Some(gpu), Some(egui_state)) =
                    (&self.window, &mut self.gpu, &mut self.egui_state)
                else {
                    return;
                };

                let raw_input = egui_state.take_egui_input(window);
                let font_size = self.config.appearance.font_size;
                let pad_x = self.config.appearance.window_padding_x;
                let pad_y = self.config.appearance.window_padding_y;
                let cell_extra_h = self.config.appearance.adjust_cell_height;

                let mut refresh_pane_idx: Option<usize> = None;
                let mut refresh_all_requested = false;
                let mut preview_body_item: Option<DrawerItem> = None;
                let mut close_body_preview = false;
                let mut invoke_action_target: Option<(
                    usize,
                    String,
                    Option<String>,
                    Option<String>,
                )> = None;
                let mut prompt_action_target: Option<(usize, String, Option<String>, String)> =
                    None;
                let mut cancel_action_prompt_pane: Option<usize> = None;
                let drawer_preview_item = self.drawer_preview_item.clone();
                let mut toggle_left_collapse = false;
                let can_collapse_left =
                    self.config.features.left_drawer_mode == LeftDrawerMode::Collapsed;
                let show_left_toggle =
                    can_collapse_left && self.config.features.left_drawer_toggle_button;
                let show_right_toggle = self.config.features.right_drawer
                    && self.config.features.right_drawer_toggle_button;
                let right_drawer_enabled = self.config.features.right_drawer;
                let busy_agent_count = self
                    .agent_states
                    .values()
                    .filter(|st| st.status != AgentStatus::Done)
                    .count();
                let mut open_drawer_requested = false;
                let mut switch_ws_target: Option<usize> = None;
                let mut switch_tab_target: Option<(usize, usize)> = None;
                let mut start_rename_idx: Option<usize> = None;
                let mut commit_rename: Option<(usize, String)> = None;
                let mut cancel_rename = false;
                let mut close_ws_idx: Option<usize> = None;
                let ime_blocking_enter = self.ui_ime_composing
                    || self
                        .last_ui_ime_commit
                        .is_some_and(|t| t.elapsed() <= std::time::Duration::from_millis(120));
                let mut renaming_idx = self.renaming_workspace_idx;
                let mut rename_buf = self.rename_buf.clone();
                let mut rename_modal = self.rename_modal.clone();
                let mut commit_modal_rename: Option<(RenameTarget, String)> = None;
                let mut cancel_modal_rename = false;
                let mut start_tab_rename: Option<usize> = None;
                let mut hovered_ws_preview: Option<(usize, Option<usize>)> = None;
                let mut select_tab_idx: Option<usize> = None;
                let mut close_tab_idx: Option<usize> = None;
                let mut new_tab_requested = false;
                let mut close_drawer_requested = false;
                let mut close_browser_requested = false;
                let mut show_raw_requested = false;
                let mut open_url_target: Option<String> = None;
                let mut preview_url_target: Option<String> = None;
                let mut send_to_pane_text: Option<String> = None;
                let browser_active = self.browser.is_some();
                let browser_url = self.browser.as_ref().map(|b| b.url.clone());
                let browser_error = self.browser_error.clone();
                let drawer_panel_w = if browser_active || drawer_preview_item.is_some() {
                    RIGHT_BROWSER_WIDTH.min((area.width + RIGHT_BROWSER_WIDTH) * 0.55)
                } else {
                    RIGHT_DRAWER_WIDTH
                };
                let mut pending_resizes: Vec<(PaneId, usize, usize)> = Vec::new();

                let selection = self.mouse_sel.selection;
                let ui_opacity = self.config.appearance.background_opacity;
                let mut computed_cell_size = self.cell_size;
                let mut computed_terminal_area: Option<CoreRect> = None;
                let ime_preedit = self.ime_preedit.clone();
                let mut ime_cursor_rect: Option<Rect> = None;
                let theme = self.theme;
                let pal = UiPalette::new(&theme);
                let show_macos_titlebar =
                    cfg!(target_os = "macos") && window.fullscreen().is_none();
                let titlebar_tabs_enabled = self.config.features.titlebar_tabs;
                let titlebar_badges_enabled = self.config.features.titlebar_status_badges;
                let window_title = window.title();
                let mut titlebar_drag_started = false;
                let mut titlebar_toggle_maximize = false;

                let mut full_output = self.egui_ctx.run_ui(raw_input, |ui| {
                    // タブ列（macOS はタイトルバー内、それ以外は専用タブバーに描画）
                    let mut tab_strip = |ui: &mut egui::Ui| -> egui::Response {
                        ui.horizontal(|ui| {
                            for (t_idx, (_tab_id, title, badge)) in active_tabs.iter().enumerate() {
                                let is_active = t_idx == active_tab_idx;
                                let fill = if is_active {
                                    pal.card_active
                                } else {
                                    pal.card
                                };
                                let stroke = if is_active {
                                    Stroke::new(1.0_f32, pal.accent)
                                } else {
                                    Stroke::NONE
                                };

                                egui::Frame::new()
                                    .fill(fill)
                                    .stroke(stroke)
                                    .corner_radius(4.0)
                                    .inner_margin(egui::Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let label_color = if is_active {
                                                pal.fg
                                            } else {
                                                pal.muted
                                            };
                                            if let Some(status) = badge {
                                                let (rect, resp) = ui.allocate_exact_size(
                                                    Vec2::splat(7.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().circle_filled(
                                                    rect.center(),
                                                    3.0,
                                                    agent_status_color(*status),
                                                );
                                                resp.on_hover_text(status.badge());
                                            }
                                            let tab_btn = ui.add(
                                                egui::Button::new(
                                                    egui::RichText::new(title)
                                                        .small()
                                                        .color(label_color),
                                                )
                                                .frame(false),
                                            );
                                            if tab_btn.double_clicked() {
                                                start_tab_rename = Some(t_idx);
                                            } else if tab_btn.clicked() {
                                                select_tab_idx = Some(t_idx);
                                            }
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("x")
                                                            .small()
                                                            .color(pal.muted),
                                                    )
                                                    .frame(false),
                                                )
                                                .clicked()
                                            {
                                                close_tab_idx = Some(t_idx);
                                            }
                                        });
                                    });
                            }

                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("+")
                                            .color(pal.accent),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                new_tab_requested = true;
                            }
                        })
                        .response
                    };
                    if show_macos_titlebar {
                        egui::Panel::top("conductty_macos_titlebar")
                            .exact_size(MACOS_TITLEBAR_HEIGHT)
                            .frame(
                                egui::Frame::new()
                                    .fill(panel_color(theme.drawer_bg, ui_opacity)),
                            )
                            .show(ui, |ui| {
                                let rect = ui.max_rect();
                                // 先に登録して、後から置くタブ/ボタンがクリックを優先して受け取れるようにする
                                let resp = ui.interact(
                                    rect,
                                    ui.scope_id().with("macos_titlebar_drag"),
                                    egui::Sense::click_and_drag(),
                                );
                                // egui はボタン下の背景にもドラッグを渡すので、操作部品上のドラッグは除外する
                                let mut control_rects: Vec<Rect> = Vec::new();
                                let badge = |ui: &mut egui::Ui, text: &str, color: Color32| {
                                    egui::Frame::new()
                                        .fill(pal.card)
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::symmetric(7, 1))
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(text).small().color(color),
                                                )
                                                .selectable(false),
                                            );
                                        });
                                };
                                let bar = rect.with_min_x(rect.left() + MACOS_TRAFFIC_LIGHT_PAD);
                                ui.scope_builder(
                                    egui::UiBuilder::new()
                                        .max_rect(bar)
                                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                                    |ui| {
                                        if titlebar_badges_enabled {
                                            ui.add_space(8.0);
                                            if right_drawer_enabled {
                                                let btn = ui
                                                    .add(
                                                        egui::Button::new(
                                                            egui::RichText::new(if right_drawer_open {
                                                                "»"
                                                            } else {
                                                                "«"
                                                            })
                                                            .color(pal.muted),
                                                        )
                                                        .frame(false),
                                                    )
                                                    .on_hover_text("Toggle right drawer");
                                                control_rects.push(btn.rect);
                                                if btn.clicked() {
                                                    if right_drawer_open {
                                                        close_drawer_requested = true;
                                                    } else {
                                                        open_drawer_requested = true;
                                                    }
                                                }
                                            }
                                            if busy_agent_count > 0 {
                                                let label = if busy_agent_count == 1 {
                                                    "● 1 agent".to_string()
                                                } else {
                                                    format!("● {busy_agent_count} agents")
                                                };
                                                let color = if has_ask_agent {
                                                    Color32::from_rgb(0xff, 0xc7, 0x77)
                                                } else {
                                                    pal.accent
                                                };
                                                badge(ui, &label, color);
                                            }
                                            if let Some((ws_name, ..)) =
                                                ws_summaries.get(active_ws_idx)
                                            {
                                                badge(ui, ws_name, pal.fg);
                                            }
                                            ui.add_space(6.0);
                                        }

                                        let rest = ui.available_rect_before_wrap();
                                        if titlebar_tabs_enabled && active_tabs.len() > 1 {
                                            ui.scope_builder(
                                                egui::UiBuilder::new().max_rect(rest).layout(
                                                    egui::Layout::left_to_right(egui::Align::Center),
                                                ),
                                                |ui| {
                                                    ui.set_clip_rect(rest.intersect(ui.clip_rect()));
                                                    control_rects.push(tab_strip(ui).rect);
                                                },
                                            );
                                        } else {
                                            let title_text = if window_title.is_empty() {
                                                "conductty"
                                            } else {
                                                window_title.as_str()
                                            };
                                            ui.painter_at(rest).text(
                                                rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                title_text,
                                                egui::FontId::proportional(12.5),
                                                pal.muted,
                                            );
                                        }
                                    },
                                );
                                let press_on_control = ui
                                    .input(|i| i.pointer.press_origin())
                                    .is_some_and(|p| control_rects.iter().any(|r| r.contains(p)));
                                if resp.drag_started() && !press_on_control {
                                    titlebar_drag_started = true;
                                }
                                if resp.double_clicked() {
                                    titlebar_toggle_maximize = true;
                                }
                            });
                    }
                    match left_drawer_mode {
                        LeftDrawerMode::Always => {
                        egui::Panel::left("conductty_left_drawer")
                            .exact_size(LEFT_DRAWER_WIDTH)
                            .resizable(false)
                            .frame(
                                egui::Frame::new()
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .inner_margin(12.0),
                            )
                            .show(ui, |ui| {
                                let footer_h = if show_left_toggle { 26.0 } else { 0.0 };
                                let total_body_h = (ui.available_height() - footer_h).max(160.0);
                                let top_h = (total_body_h * 0.42).max(80.0);

                                ui.allocate_ui(egui::vec2(ui.available_width(), top_h), |ui| {
                                    ui.horizontal(|ui| {
                                        ui.heading(
                                            egui::RichText::new("Workspaces").color(pal.fg),
                                        );
                                    });
                                    ui.separator();

                                    let ws_scroll_h = ui.available_height().max(40.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt("left_drawer_workspaces")
                                        .max_height(ws_scroll_h)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                    for (idx, (name, tab_count, active_t, pane_count, tab_names)) in
                                        ws_summaries.iter().enumerate()
                                    {
                                        let is_active = idx == active_ws_idx;
                                        let is_selected = idx == left_selected;
                                        let is_master = idx == 0;
                                        let accent = if is_master {
                                            Color32::from_rgb(0xff, 0xc7, 0x77)
                                        } else {
                                            pal.accent
                                        };
                                        let fill = if is_active {
                                            pal.card_active
                                        } else {
                                            pal.card
                                        };
                                        let stroke = if is_selected {
                                            Stroke::new(1.5_f32, accent)
                                        } else {
                                            Stroke::NONE
                                        };

                                        let mut child_interacted = false;
                                        let mut hovered_tab: Option<usize> = None;
                                        let card_resp = egui::Frame::new()
                                            .fill(fill)
                                            .stroke(stroke)
                                            .corner_radius(4.0)
                                            .inner_margin(8.0)
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                let prefix = if is_master { "★ " } else { "" };
                                                if renaming_idx == Some(idx) {
                                                    child_interacted = true;
                                                    let resp = ui.add(
                                                        egui::TextEdit::singleline(&mut rename_buf)
                                                            .desired_width(f32::INFINITY),
                                                    );
                                                    resp.request_focus();
                                                    if !ime_blocking_enter
                                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                                    {
                                                        commit_rename =
                                                            Some((idx, rename_buf.clone()));
                                                        renaming_idx = None;
                                                    } else if ui
                                                        .input(|i| i.key_pressed(egui::Key::Escape))
                                                    {
                                                        cancel_rename = true;
                                                        renaming_idx = None;
                                                    }
                                                } else {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            egui::RichText::new(format!(
                                                                "{prefix}{name}"
                                                            ))
                                                            .strong()
                                                            .color(accent),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                if !is_master {
                                                                    let close_resp =
                                                                        ui.small_button("x");
                                                                    if close_resp.contains_pointer()
                                                                    {
                                                                        child_interacted = true;
                                                                    }
                                                                    if close_resp.clicked() {
                                                                        close_ws_idx = Some(idx);
                                                                    }
                                                                }
                                                                let edit_resp =
                                                                    ui.small_button("Edit");
                                                                if edit_resp.contains_pointer() {
                                                                    child_interacted = true;
                                                                }
                                                                if edit_resp.clicked() {
                                                                    start_rename_idx = Some(idx);
                                                                }
                                                            },
                                                        );
                                                    });
                                                }

                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{tab_count} tabs · {pane_count} panes"
                                                    ))
                                                    .small()
                                                    .color(pal.muted),
                                                );

                                                if *tab_count > 1 {
                                                    ui.horizontal_wrapped(|ui| {
                                                        for t_idx in 0..*tab_count {
                                                            let t_active =
                                                                is_active && t_idx == *active_t;
                                                            let tab_label = tab_names
                                                                .get(t_idx)
                                                                .and_then(|n| n.as_deref())
                                                                .map(str::to_string)
                                                                .unwrap_or_else(|| {
                                                                    format!("Tab {}", t_idx + 1)
                                                                });
                                                            let tab_resp = ui.selectable_label(
                                                                t_active,
                                                                tab_label,
                                                            );
                                                            if tab_resp.contains_pointer() {
                                                                child_interacted = true;
                                                            }
                                                            if tab_resp.hovered() {
                                                                hovered_tab = Some(t_idx);
                                                            }
                                                            if tab_resp.clicked() {
                                                                switch_tab_target =
                                                                    Some((idx, t_idx));
                                                            }
                                                        }
                                                    });
                                                }
                                            })
                                            .response;
                                        let interact_resp = if renaming_idx != Some(idx)
                                            && !child_interacted
                                        {
                                            let resp = card_resp
                                                .interact(egui::Sense::click())
                                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if resp.clicked() {
                                                switch_ws_target = Some(idx);
                                            }
                                            Some(resp)
                                        } else {
                                            None
                                        };
                                        let card_hovered = hover_allowed
                                            && renaming_idx != Some(idx)
                                            && (card_resp.contains_pointer()
                                                || interact_resp
                                                    .as_ref()
                                                    .is_some_and(|r| r.hovered()));
                                        if card_hovered {
                                            hovered_ws_preview = Some((idx, hovered_tab));
                                            if !is_selected {
                                                ui.painter().rect_stroke(
                                                    card_resp.rect,
                                                    4.0,
                                                    Stroke::new(
                                                        1.0_f32,
                                                        accent.linear_multiply(0.65),
                                                    ),
                                                    egui::StrokeKind::Inside,
                                                );
                                            }
                                        }
                                        ui.add_space(4.0);
                                    }

                                    });
                                });

                                ui.separator();

                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("5h Usage")
                                            .strong()
                                            .color(pal.fg),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("↻").clicked() {
                                                refresh_usage_requested = true;
                                            }
                                        },
                                    );
                                });
                                if agent_usage.is_empty() {
                                    ui.label(
                                        egui::RichText::new("No 5h quota data")
                                            .small()
                                            .color(pal.dim),
                                    );
                                } else {
                                    for q in &agent_usage {
                                        let pct = q.remaining_percent.clamp(0.0, 100.0);
                                        let bar_color = if pct >= 50.0 {
                                            Color32::from_rgb(0xc3, 0xe8, 0x8d)
                                        } else if pct >= 20.0 {
                                            Color32::from_rgb(0xff, 0xc7, 0x77)
                                        } else {
                                            Color32::from_rgb(0xff, 0x75, 0x7f)
                                        };
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(&q.provider)
                                                    .small()
                                                    .strong()
                                                    .color(pal.fg),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    let reset_txt = q
                                                        .resets_in
                                                        .as_deref()
                                                        .map(|r| format!(" ({r})"))
                                                        .unwrap_or_default();
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "{pct:.0}% left{reset_txt}"
                                                        ))
                                                        .small()
                                                        .color(bar_color),
                                                    );
                                                },
                                            );
                                        });
                                        let (bar_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(ui.available_width(), 4.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(bar_rect, 2.0, pal.card);
                                        let fill_w = (bar_rect.width() * (pct / 100.0)).max(0.0);
                                        let fill_rect = Rect::from_min_size(
                                            bar_rect.min,
                                            egui::vec2(fill_w, bar_rect.height()),
                                        );
                                        ui.painter().rect_filled(fill_rect, 2.0, bar_color);
                                        ui.add_space(4.0);
                                    }
                                }

                                ui.separator();

                                let bottom_h = (ui.available_height() - footer_h).max(80.0);
                                ui.allocate_ui(egui::vec2(ui.available_width(), bottom_h), |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "AI Agents ({})",
                                                agent_entries.len()
                                            ))
                                            .strong()
                                            .color(pal.fg),
                                        );
                                        if has_ask_agent {
                                            ui.label(
                                                egui::RichText::new("ASK")
                                                    .small()
                                                    .strong()
                                                    .color(Color32::from_rgb(0xff, 0x9e, 0x64)),
                                            );
                                        }
                                    });
                                    ui.add_space(4.0);
                                    let agents_scroll_h = ui.available_height().max(40.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt("left_drawer_agents")
                                        .max_height(agents_scroll_h)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                    if agent_entries.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No active agents detected")
                                                .small()
                                                .color(pal.dim),
                                        );
                                    } else {
                                        for (ws_idx, ws_name, tab_idx, pane_id, is_focused, st) in
                                            &agent_entries
                                        {
                                            let badge_color = agent_status_color(st.status);
                                            let card_fill = if *is_focused {
                                                pal.card_active
                                            } else {
                                                pal.card
                                            };
                                            let card_stroke = if st.status == AgentStatus::Ask {
                                                Stroke::new(1.5_f32, badge_color)
                                            } else if *is_focused {
                                                Stroke::new(
                                                    1.0_f32,
                                                    pal.accent,
                                                )
                                            } else {
                                                Stroke::NONE
                                            };
                                            let resp = egui::Frame::new()
                                                .fill(card_fill)
                                                .stroke(card_stroke)
                                                .corner_radius(4.0)
                                                .inner_margin(7.0)
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        egui::Frame::new()
                                                            .fill(badge_color)
                                                            .corner_radius(3.0)
                                                            .inner_margin(egui::Margin::symmetric(
                                                                5, 1,
                                                            ))
                                                            .show(ui, |ui| {
                                                                ui.label(
                                                                    egui::RichText::new(
                                                                        st.status.badge(),
                                                                    )
                                                                    .small()
                                                                    .strong()
                                                                    .color(Color32::from_rgb(
                                                                        0x1e, 0x20, 0x30,
                                                                    )),
                                                                );
                                                            });
                                                        ui.label(
                                                            egui::RichText::new(st.kind.label())
                                                                .strong()
                                                                .color(pal.fg),
                                                        );
                                                    });
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "{ws_name} / T{} · P{}",
                                                            tab_idx + 1,
                                                            pane_id
                                                        ))
                                                        .small()
                                                        .color(pal.muted),
                                                    );
                                                    if !st.summary.is_empty() {
                                                        ui.label(
                                                            egui::RichText::new(&st.summary)
                                                                .small()
                                                                .monospace()
                                                                .color(pal.muted),
                                                        );
                                                    }
                                                })
                                                .response;
                                            if resp.interact(egui::Sense::click()).clicked() {
                                                jump_agent_target =
                                                    Some((*ws_idx, *tab_idx, *pane_id));
                                            }
                                            ui.add_space(4.0);
                                        }
                                    }
                                    });
                                });

                                if show_left_toggle {
                                    ui.separator();
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.button("<<").clicked() {
                                                toggle_left_collapse = true;
                                            }
                                        },
                                    );
                                }
                            });
                        }
                        LeftDrawerMode::Collapsed => {
                        egui::Panel::left("conductty_left_rail")
                            .exact_size(LEFT_RAIL_WIDTH)
                            .resizable(false)
                            .frame(
                                egui::Frame::new()
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .inner_margin(4.0),
                            )
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    if has_ask_agent {
                                        ui.label(
                                            egui::RichText::new("!")
                                                .strong()
                                                .color(Color32::from_rgb(0xff, 0x9e, 0x64)),
                                        );
                                    }
                                    ui.add_space(6.0);
                                    for (idx, (ws_name, _, _, _, _)) in ws_summaries.iter().enumerate() {
                                        let is_active = idx == active_ws_idx;
                                        let label = if idx == 0 {
                                            "★".to_string()
                                        } else {
                                            format!("{idx}")
                                        };
                                        let resp = ui
                                            .selectable_label(is_active, label)
                                            .on_hover_text(ws_name);
                                        if hover_allowed && resp.hovered() {
                                            hovered_ws_preview = Some((idx, None));
                                        }
                                        if resp.clicked() {
                                            switch_ws_target = Some(idx);
                                        }
                                    }
                                });
                                if show_left_toggle {
                                    ui.with_layout(
                                        egui::Layout::bottom_up(egui::Align::Center),
                                        |ui| {
                                            if ui.button(">").clicked() {
                                                toggle_left_collapse = true;
                                            }
                                        },
                                    );
                                }
                            });
                        }
                        LeftDrawerMode::Hidden => {}
                    }

                    if right_drawer_open {
                        egui::Panel::right("conductty_right_drawer")
                            .exact_size(drawer_panel_w)
                            .resizable(false)
                            .frame(
                                egui::Frame::new()
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .inner_margin(12.0),
                            )
                            .show(ui, |ui| {
                                if let Some(url) = &browser_url {
                                    ui.horizontal(|ui| {
                                        if ui.button("<- List").clicked() {
                                            close_browser_requested = true;
                                        }
                                        if url.starts_with("http://") || url.starts_with("https://") {
                                            if ui.button("External").clicked() {
                                                open_url_target = Some(url.clone());
                                            }
                                        } else if drawer_preview_item.is_some()
                                            && ui.button("Raw").clicked()
                                        {
                                            show_raw_requested = true;
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("x").clicked() {
                                                    close_drawer_requested = true;
                                                }
                                            },
                                        );
                                    });
                                    ui.separator();
                                    return;
                                }

                                if let Some(item) = &drawer_preview_item {
                                    ui.horizontal(|ui| {
                                        if ui.button("<- List").clicked() {
                                            close_body_preview = true;
                                        }
                                        if ui.small_button("Send to Pane").clicked() {
                                            send_to_pane_text = Some(format_item_for_pane(item));
                                        }
                                        if let Some(body) = &item.body
                                            && ui.small_button("Copy Body").clicked()
                                        {
                                            ui.ctx().copy_text(body.clone());
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("x").clicked() {
                                                    close_drawer_requested = true;
                                                }
                                            },
                                        );
                                    });
                                    ui.separator();
                                    if !item.subtitle.is_empty() {
                                        ui.label(
                                            egui::RichText::new(&item.subtitle)
                                                .small()
                                                .color(pal.accent),
                                        );
                                    }
                                    ui.heading(
                                        egui::RichText::new(&item.title)
                                            .color(pal.fg),
                                    );
                                    if !item.actions.is_empty() {
                                        ui.horizontal_wrapped(|ui| {
                                            for act in &item.actions {
                                                if ui.small_button(&act.label).clicked() {
                                                    if act.needs_input {
                                                        prompt_action_target = Some((
                                                            focused_drawer_pane,
                                                            act.id.clone(),
                                                            Some(item.id.clone()),
                                                            act.input_placeholder
                                                                .clone()
                                                                .unwrap_or_default(),
                                                        ));
                                                    } else {
                                                        invoke_action_target = Some((
                                                            focused_drawer_pane,
                                                            act.id.clone(),
                                                            Some(item.id.clone()),
                                                            None,
                                                        ));
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    ui.separator();
                                    let avail_h = (ui.available_height() - 28.0).max(80.0);
                                    egui::ScrollArea::vertical()
                                        .max_height(avail_h)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            render_markdown_preview(
                                                ui,
                                                item.body.as_deref().unwrap_or(""),
                                                &pal,
                                            );
                                        });
                                    ui.separator();
                                    ui.label(
                                        egui::RichText::new("b/Esc: back to list | s: send to pane")
                                            .small()
                                            .color(pal.muted),
                                    );
                                    return;
                                }

                                let current_split = drawer_panes.len().clamp(1, 3);
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let close_lbl = if show_right_toggle { ">>" } else { "x" };
                                            if ui.button(close_lbl).clicked() {
                                                close_drawer_requested = true;
                                            }
                                            let refresh_lbl = if current_split > 1 {
                                                "Refresh All"
                                            } else {
                                                "Refresh"
                                            };
                                            if ui.small_button(refresh_lbl).clicked() {
                                                refresh_all_requested = true;
                                            }
                                        },
                                    );
                                });
                                ui.separator();

                                if let Some(err) = &browser_error {
                                    ui.label(
                                        egui::RichText::new(err)
                                            .small()
                                            .color(Color32::from_rgb(0xff, 0x75, 0x7f)),
                                    );
                                }

                                if enabled_plugins.is_empty() {
                                    ui.label(
                                        egui::RichText::new(
                                            "No drawer plugins enabled in config.conductty",
                                        )
                                        .color(pal.muted),
                                    );
                                    return;
                                }

                                let footer_h = 0.0;
                                let splitter_h = 6.0;
                                let pane_count = drawer_panes.len().max(1);
                                let gap_count = pane_count.saturating_sub(1);
                                let avail_total_h =
                                    (ui.available_height() - footer_h).max(90.0 * pane_count as f32);
                                let content_total_h = (avail_total_h
                                    - splitter_h * gap_count as f32)
                                    .max(80.0 * pane_count as f32);
                                if drawer_ratios.len() != pane_count {
                                    drawer_ratios = normalize_drawer_ratios(pane_count, &[]);
                                }

                                let is_zoomed_view = drawer_zoomed && pane_count > 1;
                                for pane_idx in 0..pane_count {
                                    if is_zoomed_view && pane_idx != focused_drawer_pane {
                                        continue;
                                    }
                                    let pane_h = if is_zoomed_view {
                                        avail_total_h
                                    } else {
                                        (content_total_h * drawer_ratios[pane_idx]).max(80.0)
                                    };
                                    let is_focused = pane_idx == focused_drawer_pane;
                                    let pane_stroke = if pane_count > 1 && is_focused {
                                        Stroke::new(1.0_f32, pal.accent)
                                    } else {
                                        Stroke::NONE
                                    };

                                    let pane_resp = ui.allocate_ui(
                                        egui::vec2(ui.available_width(), pane_h),
                                        |ui| {
                                            egui::Frame::new()
                                                .stroke(pane_stroke)
                                                .corner_radius(4.0)
                                                .inner_margin(if pane_count > 1 { 4.0 } else { 0.0 })
                                                .show(ui, |ui| {
                                                    ui.set_min_height(
                                                        (pane_h - if pane_count > 1 { 8.0 } else { 0.0 })
                                                            .max(40.0),
                                                    );
                                                    let pane = &mut drawer_panes[pane_idx];

                                                    let header_title = if !pane
                                                        .snapshot
                                                        .title
                                                        .is_empty()
                                                    {
                                                        pane.snapshot.title.as_str()
                                                    } else if let Some(p) =
                                                        enabled_plugins.get(pane.plugin_idx)
                                                    {
                                                        p.name.as_str()
                                                    } else {
                                                        "Drawer"
                                                    };

                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            egui::RichText::new(header_title)
                                                                .strong()
                                                                .color(pal.fg),
                                                        );
                                                        if let Some(p) =
                                                            enabled_plugins.get(pane.plugin_idx)
                                                            && !p.category.is_empty()
                                                        {
                                                            ui.label(
                                                                egui::RichText::new(format!(
                                                                    "[{}]",
                                                                    p.category
                                                                ))
                                                                .small()
                                                                .color(pal.accent),
                                                            );
                                                        }
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                if ui.small_button("Refresh").clicked()
                                                                {
                                                                    focused_drawer_pane = pane_idx;
                                                                    refresh_pane_idx =
                                                                        Some(pane_idx);
                                                                }
                                                                if pane_count > 1 {
                                                                    let z_lbl = if is_zoomed_view {
                                                                        "Unzoom"
                                                                    } else {
                                                                        "Zoom"
                                                                    };
                                                                    if ui.small_button(z_lbl).clicked() {
                                                                        focused_drawer_pane = pane_idx;
                                                                        drawer_zoomed = !drawer_zoomed;
                                                                    }
                                                                }
                                                            },
                                                        );
                                                    });

                                                    if !pane.snapshot.actions.is_empty() {
                                                        ui.horizontal_wrapped(|ui| {
                                                            for act in &pane.snapshot.actions {
                                                                if ui
                                                                    .small_button(&act.label)
                                                                    .clicked()
                                                                {
                                                                    focused_drawer_pane = pane_idx;
                                                                    if act.needs_input {
                                                                        prompt_action_target =
                                                                            Some((
                                                                                pane_idx,
                                                                                act.id.clone(),
                                                                                None,
                                                                                act.input_placeholder
                                                                                    .clone()
                                                                                    .unwrap_or_default(),
                                                                            ));
                                                                    } else {
                                                                        invoke_action_target =
                                                                            Some((
                                                                                pane_idx,
                                                                                act.id.clone(),
                                                                                None,
                                                                                None,
                                                                            ));
                                                                    }
                                                                }
                                                            }
                                                        });
                                                    }

                                                    if let Some((act_id, item_id, placeholder)) =
                                                        &pane.input_action
                                                    {
                                                        ui.horizontal(|ui| {
                                                            let edit = egui::TextEdit::singleline(
                                                                &mut pane.input_buf,
                                                            )
                                                            .hint_text(placeholder)
                                                            .desired_width(170.0);
                                                            let resp = ui.add(edit);
                                                            resp.request_focus();
                                                            let submit = ui
                                                                .small_button("OK")
                                                                .clicked()
                                                                || ui.input(|i| {
                                                                    i.key_pressed(egui::Key::Enter)
                                                                });
                                                            let cancel = ui
                                                                .small_button("Cancel")
                                                                .clicked()
                                                                || ui.input(|i| {
                                                                    i.key_pressed(egui::Key::Escape)
                                                                });
                                                            if submit
                                                                && !pane.input_buf.trim().is_empty()
                                                            {
                                                                invoke_action_target = Some((
                                                                    pane_idx,
                                                                    act_id.clone(),
                                                                    item_id.clone(),
                                                                    Some(
                                                                        pane.input_buf
                                                                            .trim()
                                                                            .to_string(),
                                                                    ),
                                                                ));
                                                                cancel_action_prompt_pane =
                                                                    Some(pane_idx);
                                                            } else if cancel {
                                                                cancel_action_prompt_pane =
                                                                    Some(pane_idx);
                                                            }
                                                        });
                                                    }
                                                    ui.separator();

                                                    if pane.snapshot.is_loading {
                                                        ui.label(
                                                            egui::RichText::new(
                                                                "Loading plugin view...",
                                                            )
                                                            .color(pal.accent),
                                                        );
                                                    }

                                                    let is_calendar_pane = enabled_plugins
                                                        .get(pane.plugin_idx)
                                                        .is_some_and(|p| {
                                                            p.id == "calendar"
                                                                || p.category == "calendar"
                                                        });
                                                    let show_send_to_pane = enabled_plugins
                                                        .get(pane.plugin_idx)
                                                        .is_none_or(|p| p.show_send_to_pane);
                                                    let mut pane_invoke = None;
                                                    let mut pane_prompt = None;

                                                    if is_calendar_pane
                                                        && pane.snapshot.last_error.is_none()
                                                    {
                                                        render_calendar_timeline_pane(
                                                            ui,
                                                            pane,
                                                            pane_idx,
                                                            show_send_to_pane,
                                                            &mut open_url_target,
                                                            &mut preview_url_target,
                                                            &mut preview_body_item,
                                                            &mut send_to_pane_text,
                                                            &mut pane_invoke,
                                                            &mut pane_prompt,
                                                            &pal,
                                                        );
                                                    } else {
                                                        let scroll_h =
                                                            ui.available_height().max(40.0);
                                                        egui::ScrollArea::vertical()
                                                            .id_salt((
                                                                "right_drawer_pane_scroll",
                                                                pane_idx,
                                                            ))
                                                            .max_height(scroll_h)
                                                            .auto_shrink([false, false])
                                                            .scroll_bar_visibility(
                                                                egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                                            )
                                                            .show(ui, |ui| {
                                                                if let Some(err) =
                                                                    &pane.snapshot.last_error
                                                                {
                                                                    ui.horizontal_wrapped(|ui| {
                                                                        ui.add(
                                                                            egui::Label::new(
                                                                                egui::RichText::new(
                                                                                    format!(
                                                                                        "Error: {err}"
                                                                                    ),
                                                                                )
                                                                                .color(
                                                                                    Color32::from_rgb(
                                                                                        0xff, 0x75,
                                                                                        0x7f,
                                                                                    ),
                                                                                ),
                                                                            )
                                                                            .selectable(true),
                                                                        );
                                                                        if ui
                                                                            .small_button("Copy")
                                                                            .clicked()
                                                                        {
                                                                            ui.ctx()
                                                                                .copy_text(err.clone());
                                                                        }
                                                                    });
                                                                    ui.separator();
                                                                }

                                                                let mut global_idx = 0usize;
                                                                for section in
                                                                    &pane.snapshot.sections
                                                                {
                                                                    render_drawer_section(
                                                                        ui,
                                                                        section,
                                                                        &mut global_idx,
                                                                        pane.selected_idx,
                                                                        pane.scroll_to_selected,
                                                                        show_send_to_pane,
                                                                        &mut open_url_target,
                                                                        &mut preview_url_target,
                                                                        &mut preview_body_item,
                                                                        &mut send_to_pane_text,
                                                                        &mut pane_invoke,
                                                                        &mut pane_prompt,
                                                                        &pal,
                                                                    );
                                                                }
                                                            });
                                                    }
                                                    if let Some((act_id, item_id, input)) =
                                                        pane_invoke
                                                    {
                                                        focused_drawer_pane = pane_idx;
                                                        invoke_action_target = Some((
                                                            pane_idx, act_id, item_id, input,
                                                        ));
                                                    }
                                                    if let Some((act_id, item_id, ph)) =
                                                        pane_prompt
                                                    {
                                                        focused_drawer_pane = pane_idx;
                                                        prompt_action_target = Some((
                                                            pane_idx, act_id, item_id, ph,
                                                        ));
                                                    }
                                                });
                                        },
                                    );
                                    if pane_resp.response.rect.contains(
                                        ui.input(|i| i.pointer.interact_pos().unwrap_or(Pos2::new(-1.0, -1.0))),
                                    ) && ui.input(|i| i.pointer.any_pressed())
                                    {
                                        focused_drawer_pane = pane_idx;
                                    }

                                    if !is_zoomed_view && pane_idx + 1 < pane_count {
                                        let (sep_rect, sep_resp) = ui.allocate_exact_size(
                                            egui::vec2(ui.available_width(), splitter_h),
                                            egui::Sense::drag(),
                                        );
                                        if sep_resp.hovered() || sep_resp.dragged() {
                                            ui.ctx()
                                                .set_cursor_icon(egui::CursorIcon::ResizeVertical);
                                        }
                                        let line_color =
                                            if sep_resp.hovered() || sep_resp.dragged() {
                                                pal.accent
                                            } else {
                                                pal.muted.linear_multiply(0.45)
                                            };
                                        let cy = sep_rect.center().y;
                                        ui.painter().line_segment(
                                            [
                                                egui::pos2(sep_rect.left(), cy),
                                                egui::pos2(sep_rect.right(), cy),
                                            ],
                                            Stroke::new(1.0, line_color),
                                        );
                                        if sep_resp.dragged() {
                                            let dy = sep_resp.drag_delta().y;
                                            let d_ratio = dy / content_total_h;
                                            let min_ratio = (80.0 / content_total_h).min(0.45);
                                            let pair_sum = drawer_ratios[pane_idx]
                                                + drawer_ratios[pane_idx + 1];
                                            let new_top = (drawer_ratios[pane_idx] + d_ratio)
                                                .clamp(min_ratio, (pair_sum - min_ratio).max(min_ratio));
                                            drawer_ratios[pane_idx] = new_top;
                                            drawer_ratios[pane_idx + 1] =
                                                (pair_sum - new_top).max(min_ratio);
                                        }
                                    }
                                }
                            });
                    } else if show_right_toggle {
                        egui::Panel::right("conductty_right_rail")
                            .exact_size(RIGHT_RAIL_WIDTH)
                            .resizable(false)
                            .frame(
                                egui::Frame::new()
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .inner_margin(4.0),
                            )
                            .show(ui, |ui| {
                                ui.with_layout(
                                    egui::Layout::bottom_up(egui::Align::Center),
                                    |ui| {
                                        if ui.button("<").clicked() {
                                            open_drawer_requested = true;
                                        }
                                    },
                                );
                            });
                    }

                    if (!show_macos_titlebar || !titlebar_tabs_enabled) && active_tabs.len() > 1 {
                        egui::Panel::top("conductty_tab_bar")
                            .exact_size(TAB_BAR_HEIGHT)
                            .frame(
                                egui::Frame::new()
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .inner_margin(egui::Margin::symmetric(8, 4)),
                            )
                            .show(ui, |ui| {
                                tab_strip(ui);
                            });
                    }

                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            let panel_rect = ui.max_rect();
                            let actual_area = CoreRect {
                                x: panel_rect.min.x,
                                y: panel_rect.min.y,
                                width: panel_rect.width().max(100.0),
                                height: panel_rect.height().max(80.0),
                            };
                            computed_terminal_area = Some(actual_area);
                            let effective_preview_hover = select_effective_preview_hover(
                                hovered_ws_preview,
                                go_to_open,
                                prev_go_to_hover,
                                go_to_selected_target,
                                left_drawer_selecting,
                                left_selected,
                            );
                            let preview_target =
                                resolve_preview_target(&self.manager, effective_preview_hover);
                            let is_previewing = preview_target.is_some();
                            let (display_tab, preview_label) = match preview_target {
                                Some((ws_idx, tab_idx)) => {
                                    let ws = &self.manager.workspaces[ws_idx];
                                    let tab = &ws.tabs[tab_idx];
                                    let label = if ws.tabs.len() > 1 {
                                        let tab_name = tab
                                            .name
                                            .as_deref()
                                            .map(str::to_string)
                                            .unwrap_or_else(|| format!("Tab {}", tab_idx + 1));
                                        format!("PREVIEW: {} · {}", ws.name, tab_name)
                                    } else {
                                        format!("PREVIEW: {}", ws.name)
                                    };
                                    (tab, Some(label))
                                }
                                None => (self.manager.active_tab(), None),
                            };
                            let visible_panes = display_tab.visible_rects(actual_area);
                            let display_focused_pane = display_tab.focused_pane;

                            let font_id = FontId::new(font_size, FontFamily::Monospace);
                            let (char_w, row_h) = ui.fonts_mut(|f| {
                                let w = f
                                    .glyph_width(&font_id, 'M')
                                    .max(f.glyph_width(&font_id, 'W'))
                                    .max(f.glyph_width(&font_id, '0'))
                                    .max(font_size * 0.5);
                                let h = (f.row_height(&font_id).max(font_size) + cell_extra_h)
                                    .ceil();
                                (w, h)
                            });
                            computed_cell_size = (char_w, row_h);
                            if let Some(msg) = &self.mux_error {
                                ui.painter().text(
                                    panel_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    msg,
                                    font_id.clone(),
                                    rgb(theme.fg),
                                );
                            }

                            let mut glyph_cells: Vec<DrawGlyphCell> = Vec::new();
                            for (pane_id, rect) in &visible_panes {
                                let egui_rect = Rect::from_min_size(
                                    Pos2::new(rect.x, rect.y),
                                    Vec2::new(rect.width, rect.height),
                                );
                                let is_focused = !is_previewing
                                    && !floating_terminal_open
                                    && *pane_id == display_focused_pane;
                                let pane_selection = if is_previewing {
                                    None
                                } else {
                                    selection.filter(|(p, _, _)| p == pane_id)
                                };
                                let pane_hovered_link = if is_previewing {
                                    None
                                } else {
                                    hovered_link
                                        .as_ref()
                                        .filter(|(pid, _)| *pid == *pane_id)
                                        .map(|(_, link)| link)
                                };
                                let painter = ui.painter().with_clip_rect(egui_rect);

                                let border_color = if is_focused && prefix_mode {
                                    Color32::from_rgb(0xff, 0x9e, 0x64)
                                } else if is_focused && pane_resize_mode {
                                    Color32::from_rgb(0x7d, 0xcf, 0xff)
                                } else if is_focused {
                                    pal.accent
                                } else {
                                    pal.card_active
                                };
                                let border_width = if is_focused && (prefix_mode || pane_resize_mode) {
                                    2.5_f32
                                } else if is_focused {
                                    1.5_f32
                                } else {
                                    1.0_f32
                                };
                                painter.rect_stroke(
                                    egui_rect.shrink(1.0),
                                    2.0,
                                    Stroke::new(border_width, border_color),
                                    egui::StrokeKind::Inside,
                                );

                                let target_cols =
                                    ((rect.width - pad_x * 2.0) / char_w).floor().max(10.0)
                                        as usize;
                                let target_rows =
                                    ((rect.height - pad_y * 2.0) / row_h).floor().max(4.0)
                                        as usize;

                                if self.config.features.multiplexer_mode {
                                    if !is_previewing
                                        && self.mux_last_sizes.get(pane_id).copied()
                                            != Some((target_cols, target_rows))
                                    {
                                        pending_resizes.push((*pane_id, target_cols, target_rows));
                                    }
                                    if let Some(snap) = self.mux_snapshots.get(pane_id) {
                                        render_grid_snapshot(
                                            &painter,
                                            snap,
                                            rect,
                                            pad_x,
                                            pad_y,
                                            char_w,
                                            row_h,
                                            &font_id,
                                            is_focused,
                                            pane_selection,
                                            &theme,
                                            cursor_look,
                                            pane_hovered_link,
                                            &mut glyph_cells,
                                        );
                                        if is_focused {
                                            ime_cursor_rect = Some(render_ime_preedit(
                                                &painter,
                                                snap,
                                                rect,
                                                pad_x,
                                                pad_y,
                                                char_w,
                                                row_h,
                                                &font_id,
                                                &theme,
                                                ime_preedit.as_ref(),
                                            ));
                                        }
                                    }
                                } else if let Some(runtime) = self.panes.get(pane_id) {
                                    if !is_previewing
                                        && (target_cols, target_rows) != runtime.last_size
                                    {
                                        pending_resizes.push((*pane_id, target_cols, target_rows));
                                    }

                                    if let Ok(g) = runtime.grid.lock() {
                                        let snap = g.snapshot();
                                        render_grid_snapshot(
                                            &painter,
                                            &snap,
                                            rect,
                                            pad_x,
                                            pad_y,
                                            char_w,
                                            row_h,
                                            &font_id,
                                            is_focused,
                                            pane_selection,
                                            &theme,
                                            cursor_look,
                                            pane_hovered_link,
                                            &mut glyph_cells,
                                        );
                                        if is_focused {
                                            ime_cursor_rect = Some(render_ime_preedit(
                                                &painter,
                                                &snap,
                                                rect,
                                                pad_x,
                                                pad_y,
                                                char_w,
                                                row_h,
                                                &font_id,
                                                &theme,
                                                ime_preedit.as_ref(),
                                            ));
                                        }
                                        if self.config.features.kitty_graphics {
                                            let pid_val = *pane_id;
                                            self.kitty_textures.retain(|(pid, img_id), _| {
                                                *pid != pid_val || g.kitty.images.contains_key(img_id)
                                            });
                                        }
                                        if self.config.features.kitty_graphics
                                            && !g.kitty.placements.is_empty()
                                        {
                                            let clip_rect = Rect::from_min_size(
                                                Pos2::new(rect.x, rect.y),
                                                Vec2::new(rect.width, rect.height),
                                            );
                                            let clipped = painter.with_clip_rect(clip_rect);
                                            for p in &g.kitty.placements {
                                                let Some(img) = g.kitty.images.get(&p.image_id)
                                                else {
                                                    continue;
                                                };
                                                let display_row = p.row + g.scroll_offset as isize;
                                                let est_rows = p
                                                    .rows
                                                    .map(|r| r as isize)
                                                    .unwrap_or_else(|| {
                                                        ((img.height as f32 / row_h.max(1.0))
                                                            .ceil()
                                                            as isize)
                                                            .max(1)
                                                    });
                                                if display_row + est_rows <= 0
                                                    || display_row >= g.rows as isize
                                                {
                                                    continue;
                                                }
                                                let needs_upload = self
                                                    .kitty_textures
                                                    .get(&(*pane_id, p.image_id))
                                                    .is_none_or(|(_, gen_id)| *gen_id != img.generation);
                                                if needs_upload {
                                                    let expected = (img.width as usize)
                                                        .saturating_mul(img.height as usize)
                                                        .saturating_mul(4);
                                                    if img.width == 0
                                                        || img.height == 0
                                                        || img.rgba.len() != expected
                                                    {
                                                        continue;
                                                    }
                                                    let color_img =
                                                        egui::ColorImage::from_rgba_unmultiplied(
                                                            [
                                                                img.width as usize,
                                                                img.height as usize,
                                                            ],
                                                            &img.rgba,
                                                        );
                                                    let handle = ui.ctx().load_texture(
                                                        format!(
                                                            "kitty-{}-{}",
                                                            pane_id, p.image_id
                                                        ),
                                                        color_img,
                                                        egui::TextureOptions::LINEAR,
                                                    );
                                                    self.kitty_textures.insert(
                                                        (*pane_id, p.image_id),
                                                        (handle, img.generation),
                                                    );
                                                }
                                                let Some((tex, _)) =
                                                    self.kitty_textures.get(&(*pane_id, p.image_id))
                                                else {
                                                    continue;
                                                };

                                                let img_w = p
                                                    .cols
                                                    .map(|c| c as f32 * char_w)
                                                    .unwrap_or(img.width as f32);
                                                let img_h = p
                                                    .rows
                                                    .map(|r| r as f32 * row_h)
                                                    .unwrap_or(img.height as f32);
                                                let img_pos = Pos2::new(
                                                    rect.x + pad_x + p.col as f32 * char_w,
                                                    rect.y + pad_y + display_row as f32 * row_h,
                                                );
                                                let img_rect = Rect::from_min_size(
                                                    img_pos,
                                                    Vec2::new(img_w, img_h),
                                                );
                                                clipped.image(
                                                    tex.id(),
                                                    img_rect,
                                                    Rect::from_min_max(
                                                        Pos2::new(0.0, 0.0),
                                                        Pos2::new(1.0, 1.0),
                                                    ),
                                                    Color32::WHITE,
                                                );
                                            }
                                        }
                                    }
                                }

                                if let Some(pname) = self.manager.pane_name(*pane_id) {
                                    let pill_text = format!(" {pname} ");
                                    let font_pill = FontId::new(11.0, FontFamily::Monospace);
                                    let galley = painter.layout_no_wrap(
                                        pill_text,
                                        font_pill,
                                        if is_focused { pal.fg } else { pal.muted },
                                    );
                                    let pill_size = galley.size() + Vec2::new(6.0, 2.0);
                                    let pill_pos = Pos2::new(
                                        egui_rect.right() - pill_size.x - 8.0,
                                        egui_rect.top() + 6.0,
                                    );
                                    let pill_rect = Rect::from_min_size(pill_pos, pill_size);
                                    painter.rect_filled(
                                        pill_rect,
                                        3.0,
                                        if is_focused {
                                            pal.card_active
                                        } else {
                                            pal.card
                                        },
                                    );
                                    painter.galley(
                                        pill_pos + Vec2::new(3.0, 1.0),
                                        galley,
                                        if is_focused { pal.fg } else { pal.muted },
                                    );
                                }

                                if pane_mode_active {
                                    let badge_pos = Pos2::new(rect.x + 14.0, rect.y + 14.0);
                                    let badge_rect =
                                        Rect::from_min_size(badge_pos, Vec2::new(36.0, 28.0));
                                    painter.rect_filled(
                                        badge_rect,
                                        4.0,
                                        Color32::from_rgb(0xff, 0x9e, 0x64),
                                    );
                                    painter.text(
                                        badge_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        self.manager
                                            .pane_number(*pane_id)
                                            .map_or_else(String::new, |n| n.to_string()),
                                        FontId::new(16.0, FontFamily::Monospace),
                                        Color32::from_rgb(0x1e, 0x20, 0x30),
                                    );
                                }
                            }

                            if !glyph_cells.is_empty() {
                                ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                                    panel_rect,
                                    TermTextCallback {
                                        font_size,
                                        row_h,
                                        cells: glyph_cells,
                                    },
                                ));
                            }

                            let mut status_parts = Vec::new();
                            if self.config.features.multiplexer_mode {
                                status_parts.push("MUX: ON");
                            } else {
                                status_parts.push("MUX: OFF");
                            }
                            if pane_move_mode {
                                status_parts.push("PANE MOVE MODE (h/j/k/l: move, z: zoom, Enter/Esc: exit)");
                            }
                            if pane_resize_mode {
                                status_parts.push("PANE RESIZE MODE (h/j/k/l: resize, Enter/Esc: exit)");
                            }
                            if zoomed {
                                status_parts.push("ZOOMED");
                            }
                            if pane_mode_active {
                                status_parts.push("PANE MODE (press pane number, Esc: exit)");
                            }
                            let mut right_edge = actual_area.x + actual_area.width - 14.0;
                            if prefix_mode {
                                let badge_w = 64.0;
                                let badge_h = 22.0;
                                let badge_rect = Rect::from_min_size(
                                    Pos2::new(right_edge - badge_w, actual_area.y + 8.0),
                                    Vec2::new(badge_w, badge_h),
                                );
                                ui.painter().rect_filled(
                                    badge_rect,
                                    4.0,
                                    Color32::from_rgb(0xff, 0x9e, 0x64),
                                );
                                ui.painter().text(
                                    badge_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "PREFIX",
                                    FontId::new(12.0, FontFamily::Monospace),
                                    Color32::from_rgb(0x1e, 0x20, 0x30),
                                );
                                right_edge = badge_rect.left() - 10.0;
                            }
                            if !status_parts.is_empty() {
                                let label = status_parts.join(" | ");
                                let top_right = Pos2::new(right_edge, actual_area.y + 10.0);
                                ui.painter().text(
                                    top_right,
                                    egui::Align2::RIGHT_TOP,
                                    label,
                                    FontId::new(12.0, FontFamily::Monospace),
                                    pal.muted,
                                );
                            }
                            if let Some(preview_text) = preview_label {
                                ui.painter().rect_stroke(
                                    panel_rect.shrink(1.0),
                                    2.0,
                                    Stroke::new(2.0, pal.accent),
                                    egui::StrokeKind::Inside,
                                );
                                let badge_font = FontId::new(12.0, FontFamily::Monospace);
                                let badge_fg = Color32::from_rgb(0x1e, 0x20, 0x30);
                                let galley = ui.painter().layout_no_wrap(
                                    preview_text,
                                    badge_font,
                                    badge_fg,
                                );
                                let badge_size = galley.size() + Vec2::new(16.0, 6.0);
                                let badge_pos = Pos2::new(
                                    actual_area.x + (actual_area.width - badge_size.x) * 0.5,
                                    actual_area.y + 8.0,
                                );
                                let badge_rect = Rect::from_min_size(badge_pos, badge_size);
                                ui.painter().rect_filled(badge_rect, 4.0, pal.accent);
                                ui.painter().galley(
                                    badge_pos + Vec2::new(8.0, 3.0),
                                    galley,
                                    badge_fg,
                                );
                            }
                        });

                    if let Some((target, mut buf)) = rename_modal.take() {
                        let title = match target {
                            RenameTarget::Tab { tab_idx, .. } => {
                                format!("Rename Tab {}", tab_idx + 1)
                            }
                            RenameTarget::Pane(pid) => format!(
                                "Rename Pane {}",
                                self.manager.pane_number(pid).unwrap_or_default()
                            ),
                        };
                        let mut keep_open = true;
                        egui::Window::new("rename_modal")
                            .title_bar(false)
                            .collapsible(false)
                            .resizable(false)
                            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                            .fixed_size(Vec2::new(360.0, 96.0))
                            .frame(
                                egui::Frame::window(ui.style())
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .stroke(Stroke::new(1.5_f32, pal.accent))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(14)),
                            )
                            .show(ui.ctx(), |ui| {
                                ui.label(
                                    egui::RichText::new(title)
                                        .strong()
                                        .size(14.0)
                                        .color(pal.accent),
                                );
                                ui.add_space(6.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut buf)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Empty to reset"),
                                );
                                resp.request_focus();
                                if !ime_blocking_enter
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    commit_modal_rename = Some((target, buf.clone()));
                                    keep_open = false;
                                } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    cancel_modal_rename = true;
                                    keep_open = false;
                                }
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new("Enter: save (empty to reset)   Esc: cancel")
                                        .small()
                                        .color(pal.muted),
                                );
                            });
                        if keep_open {
                            rename_modal = Some((target, buf));
                        }
                    }

                    if go_to_open {
                        egui::Window::new("go_to_modal")
                            .title_bar(false)
                            .collapsible(false)
                            .resizable(false)
                            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                            .fixed_size(Vec2::new(520.0, 420.0))
                            .frame(
                                egui::Frame::window(ui.style())
                                    .fill(opaque_modal_bg(theme.drawer_bg))
                                    .stroke(Stroke::new(1.5_f32, pal.accent))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(14)),
                            )
                            .show(ui.ctx(), |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(if go_to_filtering {
                                            "Go To Space / Pane  [FILTER]"
                                        } else {
                                            "Go To Space / Pane  [VIM]"
                                        })
                                        .strong()
                                        .size(15.0)
                                        .color(pal.accent),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} pane(s)",
                                                    go_to_items.len()
                                                ))
                                                .small()
                                                .color(pal.muted),
                                            );
                                        },
                                    );
                                });
                                ui.add_space(6.0);
                                egui::Frame::NONE
                                    .fill(opaque_modal_bg(theme.drawer_bg))
                                    .stroke(Stroke::new(1.0_f32, pal.card_active))
                                    .corner_radius(4.0)
                                    .inner_margin(egui::Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        let prompt = if go_to_query.is_empty() && !go_to_filtering {
                                            "Press / to filter spaces or panes...".to_string()
                                        } else if go_to_filtering {
                                            format!("/{go_to_query}_")
                                        } else {
                                            format!("/{go_to_query}")
                                        };
                                        let color = if go_to_query.is_empty() && !go_to_filtering {
                                            pal.dim
                                        } else {
                                            pal.fg
                                        };
                                        ui.label(
                                            egui::RichText::new(prompt)
                                                .monospace()
                                                .size(13.0)
                                                .color(color),
                                        );
                                    });
                                ui.add_space(8.0);

                                egui::ScrollArea::vertical()
                                    .max_height(300.0)
                                    .show(ui, |ui| {
                                        if go_to_items.is_empty() {
                                            ui.label(
                                                egui::RichText::new("No matching panes")
                                                    .color(pal.muted),
                                            );
                                            return;
                                        }
                                        let mut last_ws: Option<usize> = None;
                                        for (idx, item) in go_to_items.iter().enumerate() {
                                            if last_ws != Some(item.ws_idx) {
                                                if last_ws.is_some() {
                                                    ui.add_space(4.0);
                                                }
                                                let ws_label = if item.ws_idx == active_ws_idx {
                                                    format!("{} (current)", item.ws_name)
                                                } else {
                                                    item.ws_name.clone()
                                                };
                                                ui.label(
                                                    egui::RichText::new(ws_label)
                                                        .strong()
                                                        .size(13.0)
                                                        .color(Color32::from_rgb(0xc3, 0xe8, 0x8d)),
                                                );
                                                last_ws = Some(item.ws_idx);
                                            }
                                            let is_selected = idx == go_to_selected_idx;
                                            let row_bg = if is_selected {
                                                pal.card
                                            } else {
                                                Color32::TRANSPARENT
                                            };
                                            let resp = egui::Frame::NONE
                                                .fill(row_bg)
                                                .corner_radius(4.0)
                                                .inner_margin(egui::Margin::symmetric(10, 5))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        let marker = if is_selected { ">" } else { " " };
                                                        let focus_tag = if item.is_focused {
                                                            " *"
                                                        } else {
                                                            ""
                                                        };
                                                        let tab_label = item
                                                            .tab_name
                                                            .as_deref()
                                                            .map(str::to_string)
                                                            .unwrap_or_else(|| {
                                                                format!("Tab {}", item.tab_idx + 1)
                                                            });
                                                        let pane_label = match &item.pane_name {
                                                            Some(name) => format!(
                                                                "{name} (Pane {})",
                                                                item.pane_number
                                                            ),
                                                            None => {
                                                                format!("Pane {}", item.pane_number)
                                                            }
                                                        };
                                                        ui.label(
                                                            egui::RichText::new(format!(
                                                                "{marker} {tab_label}  ·  {pane_label}{focus_tag}",
                                                            ))
                                                            .monospace()
                                                            .size(13.0)
                                                            .color(if is_selected {
                                                                pal.accent
                                                            } else {
                                                                pal.fg
                                                            }),
                                                        );
                                                    });
                                                })
                                                .response;
                                            if is_selected && go_to_scroll_to_selected {
                                                resp.scroll_to_me(Some(egui::Align::Center));
                                            }
                                            let row_resp = resp
                                                .interact(egui::Sense::click())
                                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if hover_allowed && row_resp.hovered() {
                                                hovered_go_to_preview =
                                                    Some((item.ws_idx, Some(item.tab_idx)));
                                            }
                                            if row_resp.clicked() {
                                                go_to_click_target = Some(item.clone());
                                            }
                                        }
                                    });

                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "j/k: move   /: filter   Enter: jump   q/Esc: close",
                                    )
                                    .small()
                                    .color(pal.muted),
                                );
                            });
                    }

                    if palette_open {
                        egui::Window::new("command_palette_modal")
                            .title_bar(false)
                            .collapsible(false)
                            .resizable(false)
                            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 80.0))
                            .fixed_size(Vec2::new(560.0, 380.0))
                            .frame(
                                egui::Frame::window(ui.style())
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .stroke(Stroke::new(1.5_f32, pal.accent))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(14)),
                            )
                            .show(ui.ctx(), |ui| {
                                egui::Frame::NONE
                                    .stroke(Stroke::new(1.0_f32, pal.card_active))
                                    .corner_radius(4.0)
                                    .inner_margin(egui::Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        let (text, color) = if palette_query.is_empty() {
                                            ("Type a command, workspace, tab, pane or theme...".to_string(), pal.dim)
                                        } else {
                                            (format!("> {palette_query}_"), pal.fg)
                                        };
                                        ui.label(
                                            egui::RichText::new(text)
                                                .monospace()
                                                .size(13.0)
                                                .color(color),
                                        );
                                    });
                                ui.add_space(8.0);
                                egui::ScrollArea::vertical()
                                    .max_height(290.0)
                                    .show(ui, |ui| {
                                        if palette_view.is_empty() {
                                            ui.label(
                                                egui::RichText::new("No matches")
                                                    .color(pal.muted),
                                            );
                                        }
                                        for (idx, item) in palette_view.iter().enumerate() {
                                            let is_selected = idx == palette_selected_idx;
                                            let resp = egui::Frame::NONE
                                                .fill(if is_selected {
                                                    pal.card
                                                } else {
                                                    Color32::TRANSPARENT
                                                })
                                                .corner_radius(4.0)
                                                .inner_margin(egui::Margin::symmetric(10, 4))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.label(
                                                        egui::RichText::new(&item.label)
                                                            .size(13.0)
                                                            .color(if is_selected {
                                                                pal.accent
                                                            } else {
                                                                pal.fg
                                                            }),
                                                    );
                                                })
                                                .response;
                                            if is_selected {
                                                resp.scroll_to_me(None);
                                            }
                                            if resp
                                                .interact(egui::Sense::click())
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                palette_click = Some(item.command.clone());
                                            }
                                        }
                                    });
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new("↑/↓: move   Enter: run   Esc: close")
                                        .small()
                                        .color(pal.muted),
                                );
                            });
                    }

                    if floating_plugin_idx.is_some() {
                        egui::Window::new("floating_plugin_modal")
                            .title_bar(false)
                            .collapsible(false)
                            .resizable(false)
                            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                            .fixed_size(Vec2::new(560.0, 440.0))
                            .frame(
                                egui::Frame::window(ui.style())
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .stroke(Stroke::new(1.5_f32, pal.accent))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(14)),
                            )
                            .show(ui.ctx(), |ui| {
                                ui.horizontal(|ui| {
                                    let mode_tag = if floating_plugin_filtering {
                                        "[FILTER]"
                                    } else {
                                        "[VIM]"
                                    };
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{floating_plugin_title}  {mode_tag}"
                                        ))
                                        .strong()
                                        .size(15.0)
                                        .color(pal.accent),
                                    );
                                    if floating_plugin_loading {
                                        ui.spinner();
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("x").clicked() {
                                                floating_plugin_close_requested = true;
                                            }
                                            if ui.small_button("Refresh").clicked() {
                                                floating_plugin_refresh_requested = true;
                                            }
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} item(s)",
                                                    floating_plugin_items.len()
                                                ))
                                                .small()
                                                .color(pal.muted),
                                            );
                                        },
                                    );
                                });
                                ui.add_space(6.0);
                                egui::Frame::NONE
                                    .fill(panel_color(theme.drawer_bg, ui_opacity))
                                    .stroke(Stroke::new(1.0_f32, pal.card_active))
                                    .corner_radius(4.0)
                                    .inner_margin(egui::Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        let prompt = if floating_plugin_query.is_empty()
                                            && !floating_plugin_filtering
                                        {
                                            "Press / to filter...".to_string()
                                        } else if floating_plugin_filtering {
                                            format!("/{floating_plugin_query}_")
                                        } else {
                                            format!("/{floating_plugin_query}")
                                        };
                                        let color = if floating_plugin_query.is_empty()
                                            && !floating_plugin_filtering
                                        {
                                            pal.dim
                                        } else {
                                            pal.fg
                                        };
                                        ui.label(
                                            egui::RichText::new(prompt)
                                                .monospace()
                                                .size(13.0)
                                                .color(color),
                                        );
                                    });
                                if let Some(err) = &floating_plugin_error {
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(err)
                                            .small()
                                            .color(Color32::from_rgb(0xff, 0x75, 0x7f)),
                                    );
                                }
                                ui.add_space(8.0);

                                egui::ScrollArea::vertical()
                                    .max_height(310.0)
                                    .show(ui, |ui| {
                                        if floating_plugin_items.is_empty() {
                                            let empty_msg = if floating_plugin_loading {
                                                "Loading..."
                                            } else {
                                                "No matching sessions"
                                            };
                                            ui.label(
                                                egui::RichText::new(empty_msg).color(pal.muted),
                                            );
                                            return;
                                        }
                                        let mut last_section: Option<String> = None;
                                        for (idx, (sec_title, item)) in
                                            floating_plugin_items.iter().enumerate()
                                        {
                                            if !sec_title.is_empty()
                                                && last_section.as_deref()
                                                    != Some(sec_title.as_str())
                                            {
                                                if last_section.is_some() {
                                                    ui.add_space(6.0);
                                                }
                                                ui.label(
                                                    egui::RichText::new(sec_title)
                                                        .small()
                                                        .strong()
                                                        .color(pal.muted),
                                                );
                                                last_section = Some(sec_title.clone());
                                            }
                                            let is_selected = idx == floating_plugin_selected_idx;
                                            let row_bg = if is_selected {
                                                pal.card_active
                                            } else {
                                                Color32::TRANSPARENT
                                            };
                                            let resp = egui::Frame::NONE
                                                .fill(row_bg)
                                                .corner_radius(4.0)
                                                .inner_margin(egui::Margin::symmetric(8, 5))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        let marker =
                                                            if is_selected { ">" } else { " " };
                                                        ui.label(
                                                            egui::RichText::new(marker)
                                                                .monospace()
                                                                .color(pal.accent),
                                                        );
                                                        if let Some(badge) = &item.badge
                                                            && !badge.is_empty()
                                                        {
                                                            let badge_col = match badge.as_str() {
                                                                "ASK" => Color32::from_rgb(
                                                                    0xff, 0x9e, 0x64,
                                                                ),
                                                                "RUN" => Color32::from_rgb(
                                                                    0x9e, 0xce, 0x6a,
                                                                ),
                                                                "WAIT" => Color32::from_rgb(
                                                                    0xe0, 0xaf, 0x68,
                                                                ),
                                                                _ => pal.accent,
                                                            };
                                                            ui.label(
                                                                egui::RichText::new(format!(
                                                                    "[{badge}]"
                                                                ))
                                                                .small()
                                                                .strong()
                                                                .color(badge_col),
                                                            );
                                                        }
                                                        ui.vertical(|ui| {
                                                            ui.label(
                                                                egui::RichText::new(&item.title)
                                                                    .strong()
                                                                    .size(13.0)
                                                                    .color(if is_selected {
                                                                        pal.accent
                                                                    } else {
                                                                        pal.fg
                                                                    }),
                                                            );
                                                            if !item.subtitle.is_empty() {
                                                                ui.label(
                                                                    egui::RichText::new(
                                                                        &item.subtitle,
                                                                    )
                                                                    .small()
                                                                    .color(pal.muted),
                                                                );
                                                            }
                                                        });
                                                    });
                                                })
                                                .response;
                                            if is_selected {
                                                resp.scroll_to_me(None);
                                            }
                                            let row_resp = resp
                                                .interact(egui::Sense::click())
                                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if row_resp.clicked() {
                                                floating_plugin_click_target = Some(item.clone());
                                            }
                                        }
                                    });

                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "j/k: move   /: filter   Enter: jump   r: refresh   q/Esc: close",
                                    )
                                    .small()
                                    .color(pal.muted),
                                );
                            });
                    }

                    if let Some(kb_snapshot) = kb_snapshot.as_ref() {
                        let prefix_label = if kb_snapshot.prefix.trim().is_empty() {
                            "(disabled)".to_string()
                        } else {
                            kb_snapshot.prefix.clone()
                        };
                        let sections: Vec<(&str, Vec<(&str, String)>)> = vec![
                            (
                                "Prefix & General",
                                vec![
                                    ("Prefix / Leader", prefix_label),
                                    ("Keybind Hints", kb_snapshot.keybind_hints.clone()),
                                    ("Reload Config", kb_snapshot.reload_config.clone()),
                                    ("Copy", kb_snapshot.copy.clone()),
                                    ("Paste", kb_snapshot.paste.clone()),
                                ],
                            ),
                            (
                                "Panes & Tabs",
                                vec![
                                    ("New Tab", kb_snapshot.new_tab.clone()),
                                    ("Next Tab", kb_snapshot.next_tab.clone()),
                                    ("Prev Tab", kb_snapshot.prev_tab.clone()),
                                    ("Rename Tab", kb_snapshot.rename_tab.clone()),
                                    ("Rename Pane", kb_snapshot.rename_pane.clone()),
                                    ("New Workspace", kb_snapshot.new_workspace.clone()),
                                    ("Split Right", kb_snapshot.split_right.clone()),
                                    ("Split Down", kb_snapshot.split_down.clone()),
                                    ("Toggle Zoom", kb_snapshot.toggle_zoom.clone()),
                                    ("Pane Mode (Number)", kb_snapshot.pane_mode.clone()),
                                    ("Pane Move Mode", kb_snapshot.pane_move_mode.clone()),
                                    ("Pane Resize Mode", kb_snapshot.pane_resize_mode.clone()),
                                    ("Focus Left", kb_snapshot.goto_left.clone()),
                                    ("Focus Down", kb_snapshot.goto_down.clone()),
                                    ("Focus Up", kb_snapshot.goto_up.clone()),
                                    ("Focus Right", kb_snapshot.goto_right.clone()),
                                ],
                            ),
                            (
                                "Navigation & Drawers",
                                vec![
                                    ("Go To (Space/Pane)", kb_snapshot.go_to.clone()),
                                    ("Command Palette", kb_snapshot.command_palette.clone()),
                                    ("Left Drawer (Spaces/AI)", kb_snapshot.toggle_left_drawer.clone()),
                                    ("Right Drawer (Plugins)", kb_snapshot.toggle_right_drawer.clone()),
                                    (
                                        "Floating Terminal",
                                        if kb_snapshot.floating_terminal.trim().is_empty() {
                                            "(unset)".to_string()
                                        } else {
                                            kb_snapshot.floating_terminal.clone()
                                        },
                                    ),
                                    (
                                        "Quick Terminal (Global)",
                                        if kb_snapshot.quick_terminal.trim().is_empty() {
                                            "(unset)".to_string()
                                        } else {
                                            kb_snapshot.quick_terminal.clone()
                                        },
                                    ),
                                ],
                            ),
                            (
                                "Go To Modal",
                                vec![
                                    ("Next Item", kb_snapshot.go_to_next.clone()),
                                    ("Prev Item", kb_snapshot.go_to_prev.clone()),
                                    ("Jump / Select", kb_snapshot.go_to_select.clone()),
                                    ("Filter Mode", kb_snapshot.go_to_filter.clone()),
                                    ("Close Modal", kb_snapshot.go_to_close.clone()),
                                ],
                            ),
                            (
                                "Right Drawer (Plugins)",
                                vec![
                                    ("Next Item", kb_snapshot.drawer_next.clone()),
                                    ("Prev Item", kb_snapshot.drawer_prev.clone()),
                                    ("Next Split Pane", kb_snapshot.drawer_next_pane.clone()),
                                    ("Prev Split Pane", kb_snapshot.drawer_prev_pane.clone()),
                                    ("Zoom Split Pane", kb_snapshot.drawer_toggle_zoom.clone()),
                                    ("Preview (In-App)", kb_snapshot.drawer_preview.clone()),
                                    ("Open (Browser)", kb_snapshot.drawer_open.clone()),
                                    ("Send to Pane", kb_snapshot.drawer_send_to_pane.clone()),
                                    ("Refresh", kb_snapshot.drawer_refresh.clone()),
                                    ("Close Drawer", kb_snapshot.drawer_close.clone()),
                                ],
                            ),
                        ];
                        egui::Window::new("keybind_hints_modal")
                            .title_bar(false)
                            .collapsible(false)
                            .resizable(false)
                            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                            .fixed_size(Vec2::new(560.0, 460.0))
                            .frame(
                                egui::Frame::window(ui.style())
                                    .fill(opaque_modal_bg(theme.drawer_bg))
                                    .stroke(Stroke::new(1.5_f32, Color32::from_rgb(0xff, 0x9e, 0x64)))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(16)),
                            )
                            .show(ui.ctx(), |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Keybind Hints (Current Config)")
                                            .strong()
                                            .size(15.0)
                                            .color(Color32::from_rgb(0xff, 0x9e, 0x64)),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new("j/k: scroll   Esc: close")
                                                    .small()
                                                    .color(pal.muted),
                                            );
                                        },
                                    );
                                });
                                ui.separator();
                                let scroll_out = egui::ScrollArea::vertical()
                                    .max_height(390.0)
                                    .auto_shrink([false, false])
                                    .vertical_scroll_offset(hints_scroll_offset)
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        for (heading, rows) in &sections {
                                            ui.add_space(4.0);
                                            ui.label(
                                                egui::RichText::new(*heading)
                                                    .strong()
                                                    .size(13.0)
                                                    .color(pal.accent),
                                            );
                                            for (label, keys) in rows {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(format!("{label:<24}"))
                                                            .monospace()
                                                            .size(12.5)
                                                            .color(pal.muted),
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(keys)
                                                            .monospace()
                                                            .strong()
                                                            .size(12.5)
                                                            .color(Color32::from_rgb(0xc3, 0xe8, 0x8d)),
                                                    );
                                                });
                                            }
                                        }
                                    });
                                hints_scroll_offset = scroll_out.state.clamped_offset().y;
                                hints_max_scroll = (scroll_out.content_size.y
                                    - scroll_out.inner_rect.height())
                                .max(0.0);
                            });
                    }
                    if floating_terminal_open
                        && let Some(floating_rt) = &self.floating_terminal
                    {
                        let screen_rect = ui.ctx().content_rect();
                        let float_rect = floating_terminal_rect(
                            screen_rect,
                            self.config.features.floating_terminal_position,
                        );
                        let win_bg = panel_color(theme.bg, ui_opacity.max(0.94));
                        let font_id = FontId::new(font_size, FontFamily::Monospace);
                        let (char_w, row_h) = computed_cell_size;
                        let win_resp = egui::Area::new(egui::Id::NULL.with("floating_terminal"))
                            .order(egui::Order::Foreground)
                            .fixed_pos(float_rect.min)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::window(ui.style())
                                    .fill(win_bg)
                                    .stroke(Stroke::new(1.5_f32, pal.accent))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.set_min_size(float_rect.size());
                                        ui.set_max_size(float_rect.size());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Floating Terminal")
                                            .strong()
                                            .size(13.0)
                                            .color(pal.accent),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("×").clicked() {
                                                floating_close_requested = true;
                                            }
                                            if !floating_hotkey_label.is_empty() {
                                                ui.label(
                                                    egui::RichText::new(&floating_hotkey_label)
                                                        .small()
                                                        .monospace()
                                                        .color(pal.muted),
                                                );
                                            }
                                        },
                                    );
                                });
                                ui.separator();

                                let avail = ui.available_rect_before_wrap();
                                let term_egui_rect = Rect::from_min_size(
                                    avail.min,
                                    Vec2::new(avail.width().max(100.0), avail.height().max(80.0)),
                                );
                                let _ = ui.allocate_rect(term_egui_rect, egui::Sense::hover());
                                let core_rect = CoreRect {
                                    x: term_egui_rect.min.x,
                                    y: term_egui_rect.min.y,
                                    width: term_egui_rect.width(),
                                    height: term_egui_rect.height(),
                                };
                                floating_term_rect = Some(core_rect);

                                let target_cols =
                                    ((core_rect.width - pad_x * 2.0) / char_w).floor().max(10.0)
                                        as usize;
                                let target_rows =
                                    ((core_rect.height - pad_y * 2.0) / row_h).floor().max(4.0)
                                        as usize;
                                if (target_cols, target_rows) != floating_rt.last_size {
                                    floating_resize = Some((target_cols, target_rows));
                                }

                                let painter = ui.painter().with_clip_rect(term_egui_rect);
                                painter.rect_filled(term_egui_rect, 4.0, win_bg);
                                let mut float_glyphs: Vec<DrawGlyphCell> = Vec::new();
                                if let Ok(g) = floating_rt.grid.lock() {
                                    let snap = g.snapshot();
                                    render_grid_snapshot(
                                        &painter,
                                        &snap,
                                        &core_rect,
                                        pad_x,
                                        pad_y,
                                        char_w,
                                        row_h,
                                        &font_id,
                                        true,
                                        selection.filter(|(p, _, _)| *p == FLOATING_PANE_ID),
                                        &theme,
                                        cursor_look,
                                        hovered_link
                                            .as_ref()
                                            .filter(|(pid, _)| *pid == FLOATING_PANE_ID)
                                            .map(|(_, link)| link),
                                        &mut float_glyphs,
                                    );
                                    ime_cursor_rect = Some(render_ime_preedit(
                                        &painter,
                                        &snap,
                                        &core_rect,
                                        pad_x,
                                        pad_y,
                                        char_w,
                                        row_h,
                                        &font_id,
                                        &theme,
                                        ime_preedit.as_ref(),
                                    ));
                                }
                                if !float_glyphs.is_empty() {
                                    painter.add(egui_wgpu::Callback::new_paint_callback(
                                        term_egui_rect,
                                        TermTextCallback {
                                            font_size,
                                            row_h,
                                            cells: float_glyphs,
                                        },
                                    ));
                                }
                                    });
                            });
                        let r = win_resp.response.rect;
                        floating_window_rect = Some(CoreRect {
                            x: r.min.x,
                            y: r.min.y,
                            width: r.width(),
                            height: r.height(),
                        });
                    }
                    if floating_browser_open {
                        let screen_rect = ui.ctx().content_rect();
                        let (rel_rect, _) = floating_browser_bounds(
                            (screen_rect.width(), screen_rect.height()),
                            floating_browser_pos,
                            FLOATING_BROWSER_TOOLBAR_HEIGHT,
                        );
                        let frame_min = Pos2::new(
                            screen_rect.min.x + rel_rect.x,
                            screen_rect.min.y + rel_rect.y,
                        );
                        let frame_size = Vec2::new(rel_rect.width, rel_rect.height);
                        let win_bg = panel_color(theme.bg, ui_opacity.max(0.96));
                        egui::Area::new(egui::Id::NULL.with("floating_browser"))
                            .order(egui::Order::Foreground)
                            .fixed_pos(frame_min)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::window(ui.style())
                                    .fill(win_bg)
                                    .stroke(Stroke::new(1.5_f32, pal.accent))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(0))
                                    .show(ui, |ui| {
                                        ui.set_min_size(frame_size);
                                        ui.set_max_size(frame_size);
                                        ui.allocate_ui(
                                            Vec2::new(
                                                frame_size.x,
                                                FLOATING_BROWSER_TOOLBAR_HEIGHT,
                                            ),
                                            |ui| {
                                                ui.set_min_size(Vec2::new(
                                                    frame_size.x,
                                                    FLOATING_BROWSER_TOOLBAR_HEIGHT,
                                                ));
                                                ui.add_space(4.0);
                                                egui::ScrollArea::horizontal()
                                                    .id_salt("fb_tabs_scroll")
                                                    .max_height(FLOATING_BROWSER_TAB_BAR_HEIGHT - 4.0)
                                                    .show(ui, |ui| {
                                                        ui.horizontal(|ui| {
                                                            ui.add_space(8.0);
                                                            for (idx, (title, is_active)) in
                                                                fb_tabs.iter().enumerate()
                                                            {
                                                                let tab_fill = if *is_active {
                                                                    pal.card
                                                                } else {
                                                                    Color32::TRANSPARENT
                                                                };
                                                                let tab_stroke = if *is_active {
                                                                    Stroke::new(1.0, pal.accent)
                                                                } else {
                                                                    Stroke::new(
                                                                        1.0,
                                                                        pal.dim.gamma_multiply(0.5),
                                                                    )
                                                                };
                                                                egui::Frame::NONE
                                                                    .fill(tab_fill)
                                                                    .stroke(tab_stroke)
                                                                    .corner_radius(5.0)
                                                                    .inner_margin(egui::Margin::symmetric(
                                                                        6, 2,
                                                                    ))
                                                                    .show(ui, |ui| {
                                                                        ui.horizontal(|ui| {
                                                                            ui.spacing_mut()
                                                                                .item_spacing
                                                                                .x = 4.0;
                                                                            let label_color =
                                                                                if *is_active {
                                                                                    pal.fg
                                                                                } else {
                                                                                    pal.muted
                                                                                };
                                                                            if ui
                                                                                .add(
                                                                                    egui::Button::new(
                                                                                        egui::RichText::new(
                                                                                            title,
                                                                                        )
                                                                                        .size(11.5)
                                                                                        .color(
                                                                                            label_color,
                                                                                        ),
                                                                                    )
                                                                                    .frame(false),
                                                                                )
                                                                                .clicked()
                                                                            {
                                                                                fb_switch_tab =
                                                                                    Some(idx);
                                                                            }
                                                                            if ui
                                                                                .add(
                                                                                    egui::Button::new(
                                                                                        egui::RichText::new(
                                                                                            "×",
                                                                                        )
                                                                                        .size(11.5)
                                                                                        .color(
                                                                                            pal.muted,
                                                                                        ),
                                                                                    )
                                                                                    .frame(false),
                                                                                )
                                                                                .clicked()
                                                                            {
                                                                                fb_close_tab =
                                                                                    Some(idx);
                                                                            }
                                                                        });
                                                                    });
                                                            }
                                                            if ui
                                                                .small_button("+")
                                                                .on_hover_text("New Tab")
                                                                .clicked()
                                                            {
                                                                fb_new_tab = true;
                                                            }
                                                        });
                                                    });
                                                ui.add_space(2.0);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(8.0);
                                                    if ui
                                                        .add_enabled(
                                                            fb_can_go_back,
                                                            egui::Button::new("<").small(),
                                                        )
                                                        .clicked()
                                                    {
                                                        fb_back = true;
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            fb_can_go_forward,
                                                            egui::Button::new(">").small(),
                                                        )
                                                        .clicked()
                                                    {
                                                        fb_forward = true;
                                                    }
                                                    if ui.small_button("↻").clicked() {
                                                        fb_reload = true;
                                                    }
                                                    let right_controls_w = 140.0_f32;
                                                    let edit_w = (ui.available_width()
                                                        - right_controls_w)
                                                        .max(120.0);
                                                    let edit_resp = ui.add_sized(
                                                        Vec2::new(edit_w, 24.0),
                                                        egui::TextEdit::singleline(
                                                            &mut fb_url_input,
                                                        )
                                                        .hint_text("URL or search..."),
                                                    );
                                                    if fb_request_url_focus {
                                                        edit_resp.request_focus();
                                                        if let Some(mut state) =
                                                            egui::TextEdit::load_state(
                                                                ui.ctx(),
                                                                edit_resp.id,
                                                            )
                                                        {
                                                            let ccursor = egui::text::CCursor::new(
                                                                fb_url_input.chars().count(),
                                                            );
                                                            state.cursor.set_char_range(Some(
                                                                egui::text::CCursorRange::two(
                                                                    egui::text::CCursor::new(0),
                                                                    ccursor,
                                                                ),
                                                            ));
                                                            state.store(ui.ctx(), edit_resp.id);
                                                        }
                                                    }
                                                    if fb_clear_url_focus {
                                                        edit_resp.surrender_focus();
                                                    }
                                                    fb_url_focused = edit_resp.has_focus();
                                                    if edit_resp.lost_focus()
                                                        && ui.input(|i| {
                                                            i.key_pressed(egui::Key::Enter)
                                                        })
                                                        && let Some(resolved) =
                                                            browser::resolve_browser_input(
                                                                &fb_url_input,
                                                            )
                                                    {
                                                        fb_navigate_url = Some(resolved);
                                                    }
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.add_space(8.0);
                                                            if ui.small_button("×").clicked() {
                                                                fb_close_requested = true;
                                                            }
                                                            if ui.small_button("External").clicked()
                                                                && let Some(resolved) =
                                                                    browser::resolve_browser_input(
                                                                        &fb_url_input,
                                                                    )
                                                            {
                                                                fb_open_external = Some(resolved);
                                                            }
                                                            if ui.small_button("Copy").clicked() {
                                                                ui.ctx().copy_text(
                                                                    fb_url_input.clone(),
                                                                );
                                                            }
                                                        },
                                                    );
                                                });
                                            },
                                        );
                                        let body_h = (frame_size.y
                                            - FLOATING_BROWSER_TOOLBAR_HEIGHT)
                                            .max(40.0);
                                        if let Some(err) = &floating_browser_error {
                                            ui.centered_and_justified(|ui| {
                                                ui.label(
                                                    egui::RichText::new(err)
                                                        .color(Color32::LIGHT_RED),
                                                );
                                            });
                                        } else {
                                            let (_, _) = ui.allocate_space(Vec2::new(
                                                frame_size.x,
                                                body_h,
                                            ));
                                        }
                                    });
                            });
                    }
                    if let Some((ref msg, started)) = copy_toast {
                        let elapsed = started.elapsed().as_secs_f32();
                        let duration = 1.6_f32;
                        let fade = 0.35_f32;
                        if elapsed < duration {
                            let alpha = if elapsed > duration - fade {
                                ((duration - elapsed) / fade).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            let bg = pal.card.gamma_multiply(alpha * 0.95);
                            let border = pal.accent.gamma_multiply(alpha * 0.75);
                            let text_color = pal.fg.gamma_multiply(alpha);
                            egui::Area::new(egui::Id::NULL.with("copy_toast"))
                                .order(egui::Order::Foreground)
                                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -28.0))
                                .interactable(false)
                                .show(ui.ctx(), |ui| {
                                    egui::Frame::NONE
                                        .fill(bg)
                                        .stroke(egui::Stroke::new(1.0, border))
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::symmetric(14, 7))
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(msg)
                                                    .size(13.0)
                                                    .strong()
                                                    .color(text_color),
                                            );
                                        });
                                });
                        }
                    }
                });

                if titlebar_drag_started {
                    let _ = window.drag_window();
                }
                if titlebar_toggle_maximize {
                    window.set_maximized(!window.is_maximized());
                }
                self.cell_size = computed_cell_size;
                if let Some(actual_area) = computed_terminal_area {
                    self.last_terminal_area = Some(actual_area);
                }
                self.floating_terminal_rect = floating_window_rect;
                self.floating_terminal_terminal_rect = floating_term_rect;
                self.floating_browser_url_input = fb_url_input;
                self.floating_browser_url_focused = fb_url_focused;
                self.keybind_hints_scroll_offset = hints_scroll_offset;
                self.keybind_hints_max_scroll = hints_max_scroll;
                let egui_wants_repaint = full_output
                    .viewport_output
                    .get(&egui::ViewportId::ROOT)
                    .is_some_and(|v| v.repaint_delay.is_zero());

                // egui_winit が毎フレーム set_ime_allowed(false) を呼んで Windows IME (TSF) が
                // 「あ」固定になるのを防ぐため、端末用 IME 出力を常に Some に保つ
                let mut platform_output = std::mem::take(&mut full_output.platform_output);
                if platform_output.ime.is_none() {
                    let cursor_rect = ime_cursor_rect.unwrap_or_else(|| {
                        Rect::from_min_size(Pos2::new(10.0, 10.0), Vec2::new(10.0, 20.0))
                    });
                    platform_output.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Terminal,
                        rect: cursor_rect,
                        cursor_rect,
                        should_interrupt_composition: false,
                    });
                }
                if hovered_link.is_some() {
                    platform_output.cursor_icon = egui::CursorIcon::PointingHand;
                }
                egui_state.handle_platform_output(window, platform_output);

                let bg_alpha = self.config.appearance.background_opacity;
                let mut bg = if gpu.config.alpha_mode == wgpu::CompositeAlphaMode::PostMultiplied {
                    bg_from_rgb(self.theme.bg, 1.0)
                } else {
                    bg_from_rgb(self.theme.bg, bg_alpha)
                };
                bg.a = bg_alpha.clamp(0.0, 1.0) as f64;
                match gpu.render_egui(window, &self.egui_ctx, full_output, bg) {
                    RenderStatus::Ok => {}
                    RenderStatus::Reconfigure => {
                        let size = window.inner_size();
                        gpu.resize(size.width, size.height);
                    }
                }

                let mut need_redraw = egui_wants_repaint;
                if let Some((cols, rows)) = floating_resize
                    && let Some(pane) = self.floating_terminal.as_mut()
                {
                    pane.last_size = (cols, rows);
                    if let Ok(mut g) = pane.grid.lock() {
                        g.resize(cols, rows);
                    }
                    let _ = pane.pty.resize(cols as u16, rows as u16);
                    need_redraw = true;
                }
                if floating_close_requested {
                    self.close_floating_terminal();
                    need_redraw = true;
                }
                if let Some((ws_idx, tab_idx, pane_id)) = jump_agent_target {
                    self.jump_to_pane(ws_idx, tab_idx, pane_id);
                    need_redraw = true;
                }
                if let Some(item) = go_to_click_target {
                    self.jump_to_go_to_item(&item);
                    need_redraw = true;
                }
                if let Some(command) = palette_click {
                    self.run_palette_command(command);
                    need_redraw = true;
                }
                if floating_plugin_close_requested {
                    self.floating_plugin_idx = None;
                    self.floating_plugin_filtering = false;
                    self.floating_plugin_query.clear();
                    need_redraw = true;
                } else if let Some(fp_idx) = floating_plugin_idx {
                    if floating_plugin_refresh_requested {
                        self.trigger_floating_plugin_fetch(fp_idx);
                        need_redraw = true;
                    }
                    if let Some(item) = floating_plugin_click_target {
                        self.activate_floating_plugin_item(fp_idx, item);
                        need_redraw = true;
                    }
                }
                self.rename_buf = rename_buf;
                self.rename_modal = rename_modal;
                if cancel_modal_rename {
                    self.rename_modal = None;
                    need_redraw = true;
                }
                if let Some((target, new_name)) = commit_modal_rename {
                    match target {
                        RenameTarget::Tab { ws_idx, tab_idx } => {
                            if self.config.features.multiplexer_mode {
                                self.send_mux_action(MuxRequest::RenameTab {
                                    ws_idx,
                                    tab_idx,
                                    name: new_name,
                                });
                            } else {
                                self.manager.rename_tab(ws_idx, tab_idx, new_name);
                            }
                        }
                        RenameTarget::Pane(pane_id) => {
                            if self.config.features.multiplexer_mode {
                                self.send_mux_action(MuxRequest::RenamePane {
                                    pane_id,
                                    name: new_name,
                                });
                            } else {
                                self.manager.rename_pane(pane_id, new_name);
                            }
                        }
                    }
                    self.rename_modal = None;
                    need_redraw = true;
                }
                if let Some(tab_idx) = start_tab_rename {
                    let ws_idx = self.manager.active_workspace;
                    let current = self
                        .manager
                        .workspaces
                        .get(ws_idx)
                        .and_then(|ws| ws.tabs.get(tab_idx))
                        .and_then(|t| t.name.clone())
                        .unwrap_or_default();
                    self.rename_modal = Some((RenameTarget::Tab { ws_idx, tab_idx }, current));
                    need_redraw = true;
                }
                if cancel_rename {
                    self.renaming_workspace_idx = None;
                    need_redraw = true;
                }
                if let Some((idx, new_name)) = commit_rename {
                    if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::RenameWorkspace {
                            idx,
                            name: new_name,
                        });
                    } else {
                        self.manager.rename_workspace(idx, new_name);
                    }
                    self.renaming_workspace_idx = None;
                    need_redraw = true;
                }
                if let Some(idx) = start_rename_idx
                    && let Some(ws) = self.manager.workspaces.get(idx)
                {
                    self.rename_buf = ws.name.clone();
                    self.renaming_workspace_idx = Some(idx);
                    need_redraw = true;
                }
                if let Some(idx) = close_ws_idx {
                    if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::CloseWorkspace { idx });
                    } else {
                        let closed = self.manager.close_workspace(idx);
                        for pid in closed {
                            self.cleanup_closed_pane(pid);
                        }
                        if self.left_drawer_selected_idx >= self.manager.workspaces.len() {
                            self.left_drawer_selected_idx = self.manager.workspaces.len() - 1;
                        }
                    }
                    need_redraw = true;
                }
                if toggle_left_collapse {
                    self.handle_action(Action::ToggleLeftDrawerCollapse);
                    need_redraw = true;
                }
                if fb_back
                    && let Some(tab) = self.floating_browser_mgr.active_tab()
                    && let Some(fb) = &tab.browser
                {
                    fb.go_back();
                    need_redraw = true;
                }
                if fb_forward
                    && let Some(tab) = self.floating_browser_mgr.active_tab()
                    && let Some(fb) = &tab.browser
                {
                    fb.go_forward();
                    need_redraw = true;
                }
                if fb_reload
                    && let Some(tab) = self.floating_browser_mgr.active_tab()
                    && let Some(fb) = &tab.browser
                {
                    fb.reload();
                    need_redraw = true;
                }
                if let Some(url) = fb_navigate_url {
                    self.navigate_active_floating_browser_tab(url);
                    need_redraw = true;
                }
                if fb_new_tab {
                    self.open_new_floating_browser_tab();
                    need_redraw = true;
                }
                if let Some(idx) = fb_switch_tab {
                    self.switch_floating_browser_tab(idx);
                    need_redraw = true;
                }
                if let Some(idx) = fb_close_tab {
                    self.close_floating_browser_tab(idx);
                    need_redraw = true;
                }
                if let Some(url) = fb_open_external {
                    open_url(&url);
                }
                if fb_close_requested {
                    self.close_floating_browser();
                    need_redraw = true;
                }
                if hovered_ws_preview != self.hovered_ws_preview {
                    self.hovered_ws_preview = hovered_ws_preview;
                    need_redraw = true;
                }
                if hovered_go_to_preview != self.hovered_go_to_preview {
                    self.hovered_go_to_preview = hovered_go_to_preview;
                    need_redraw = true;
                }
                if let Some(ws_idx) = switch_ws_target {
                    if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::SwitchWorkspace { idx: ws_idx });
                    } else {
                        self.manager.switch_workspace(ws_idx);
                    }
                    self.left_drawer_selected_idx = ws_idx;
                    need_redraw = true;
                }
                if let Some((ws_idx, tab_idx)) = switch_tab_target {
                    if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::SwitchWorkspace { idx: ws_idx });
                        self.send_mux_action(MuxRequest::SwitchTab { idx: tab_idx });
                    } else {
                        self.manager.switch_workspace(ws_idx);
                        self.manager.switch_tab(tab_idx);
                    }
                    self.left_drawer_selected_idx = ws_idx;
                    need_redraw = true;
                }
                if new_tab_requested {
                    self.handle_action(Action::NewTab);
                    need_redraw = true;
                }
                if let Some(t_idx) = select_tab_idx {
                    if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::SwitchTab { idx: t_idx });
                    } else {
                        self.manager.switch_tab(t_idx);
                    }
                    need_redraw = true;
                }
                if let Some(t_idx) = close_tab_idx {
                    if self.config.features.multiplexer_mode {
                        self.send_mux_action(MuxRequest::CloseTab { idx: t_idx });
                    } else {
                        let (closed_panes, keep_running) = self.manager.close_tab(t_idx);
                        for pid in closed_panes {
                            self.cleanup_closed_pane(pid);
                        }
                        if !keep_running {
                            self.save_session();
                            event_loop.exit();
                            return;
                        }
                    }
                    need_redraw = true;
                }
                if open_drawer_requested {
                    self.right_drawer_open = true;
                    let mut to_refresh = Vec::new();
                    for (i, pane) in self.right_drawer_panes.iter().enumerate() {
                        if pane.snapshot.sections.is_empty() && !pane.snapshot.is_loading {
                            to_refresh.push(i);
                        }
                    }
                    for i in to_refresh {
                        self.trigger_drawer_refresh_pane(i);
                    }
                    need_redraw = true;
                }
                if close_drawer_requested {
                    self.right_drawer_open = false;
                    if self.browser.take().is_some()
                        && let Some(w) = &self.window
                    {
                        focus_window_if_allowed(w);
                    }
                    self.router.mode = InputMode::Normal;
                    need_redraw = true;
                }
                if close_browser_requested || show_raw_requested {
                    if self.browser.take().is_some()
                        && let Some(w) = &self.window
                    {
                        focus_window_if_allowed(w);
                    }
                    // Raw は本文テキスト表示へ、<- List はリストへ戻る
                    if close_browser_requested {
                        self.drawer_preview_item = None;
                    }
                    need_redraw = true;
                }
                self.focused_drawer_pane =
                    focused_drawer_pane.min(self.right_drawer_panes.len().saturating_sub(1));
                self.drawer_zoomed = drawer_zoomed && self.right_drawer_panes.len() > 1;
                if drawer_ratios.len() == self.right_drawer_ratios.len() {
                    self.right_drawer_ratios = drawer_ratios;
                }
                for (i, pane_ui) in drawer_panes.into_iter().enumerate() {
                    if let Some(pane) = self.right_drawer_panes.get_mut(i) {
                        pane.input_buf = pane_ui.input_buf;
                        if pane.selected_idx != pane_ui.selected_idx {
                            pane.selected_idx = pane_ui.selected_idx;
                            pane.scroll_to_selected = pane_ui.scroll_to_selected;
                            need_redraw = true;
                        }
                        if pane.hovered_item_idx != pane_ui.hovered_item_idx {
                            pane.hovered_item_idx = pane_ui.hovered_item_idx;
                            need_redraw = true;
                        }
                    }
                }
                if close_body_preview {
                    self.drawer_preview_item = None;
                    need_redraw = true;
                }
                if let Some(item) = preview_body_item {
                    self.open_body_preview(item);
                    need_redraw = true;
                }
                if let Some(p_idx) = cancel_action_prompt_pane
                    && let Some(pane) = self.right_drawer_panes.get_mut(p_idx)
                {
                    pane.input_action = None;
                    pane.input_buf.clear();
                    need_redraw = true;
                }
                if let Some((p_idx, act_id, item_id, ph)) = prompt_action_target
                    && let Some(pane) = self.right_drawer_panes.get_mut(p_idx)
                {
                    pane.input_action = Some((act_id, item_id, ph));
                    pane.input_buf.clear();
                    need_redraw = true;
                }
                if let Some((p_idx, act_id, item_id, input)) = invoke_action_target {
                    self.trigger_drawer_action(p_idx, act_id, item_id, input);
                    need_redraw = true;
                }
                if let Some(pane_idx) = refresh_pane_idx {
                    self.trigger_drawer_refresh_pane(pane_idx);
                    need_redraw = true;
                }
                if refresh_all_requested {
                    self.trigger_drawer_refresh_all();
                    need_redraw = true;
                }
                if refresh_usage_requested {
                    self.trigger_agent_usage_refresh();
                    need_redraw = true;
                }
                if let Some(url) = preview_url_target {
                    self.open_url_by_config(url);
                    need_redraw = true;
                }
                if let Some(url) = open_url_target {
                    open_url(&url);
                }
                if let Some(text) = send_to_pane_text {
                    self.send_text_to_focused_pane(&text);
                }
                for (pane_id, cols, rows) in pending_resizes {
                    if self.config.features.multiplexer_mode {
                        if !self.mux_snapshots.is_empty() {
                            self.mux_last_sizes.insert(pane_id, (cols, rows));
                            self.send_mux_action(MuxRequest::ResizePane {
                                pane_id,
                                cols,
                                rows,
                            });
                            need_redraw = true;
                        }
                    } else if let Some(runtime) = self.panes.get_mut(&pane_id) {
                        runtime.last_size = (cols, rows);
                        if let Ok(mut g) = runtime.grid.lock() {
                            g.resize(cols, rows);
                        }
                        let _ = runtime.pty.resize(cols as u16, rows as u16);
                        need_redraw = true;
                    }
                }
                self.schedule_deferred_agent_scan();
                // Running は出力停止から AGENT_RUNNING_GRACE 経過で解除されるので、その時刻に 1 回だけ起こす
                // (+300ms は should_throttle_agent_scan の 250ms に弾かれないための余裕)
                let grace_ms = term_core::agent::AGENT_RUNNING_GRACE.as_millis() as u64;
                let now_ms = self.agent_scan_start.elapsed().as_millis() as u64;
                if let Some(expiry_ms) = self
                    .agent_states
                    .values()
                    .filter(|st| st.status == AgentStatus::Running)
                    .map(|st| st.last_changed_ms + grace_ms)
                    .filter(|&ms| ms > now_ms)
                    .min()
                {
                    let grace_deadline =
                        self.agent_scan_start + std::time::Duration::from_millis(expiry_ms + 300);
                    self.pending_redraw_deadline = Some(
                        self.pending_redraw_deadline
                            .map_or(grace_deadline, |d| d.min(grace_deadline)),
                    );
                }
                // 非表示・非フォーカス時でもエージェント状態遷移（Ask/完了通知）を検知する
                self.refresh_agent_states();
                // カーソルが点滅するなら、表示と非表示が切り替わる時刻に描き直す
                let focused = self.manager.active_tab().focused_pane;
                if self.window_focused && self.cursor_look().for_pane(&self.pane_modes(focused)).1 {
                    let interval = CURSOR_BLINK_INTERVAL.as_millis();
                    let elapsed = self.cursor_blink_epoch.elapsed().as_millis();
                    let next = self.cursor_blink_epoch
                        + std::time::Duration::from_millis(
                            ((elapsed / interval + 1) * interval) as u64,
                        );
                    self.pending_redraw_deadline =
                        Some(self.pending_redraw_deadline.map_or(next, |d| d.min(next)));
                }
                if let Some((_, started)) = self.copy_toast {
                    let duration = std::time::Duration::from_millis(1600);
                    let fade_start = std::time::Duration::from_millis(1250);
                    let elapsed = started.elapsed();
                    if elapsed >= duration {
                        self.copy_toast = None;
                        need_redraw = true;
                    } else {
                        let next = if elapsed < fade_start {
                            started + fade_start
                        } else {
                            std::time::Instant::now() + std::time::Duration::from_millis(33)
                        };
                        self.pending_redraw_deadline =
                            Some(self.pending_redraw_deadline.map_or(next, |d| d.min(next)));
                    }
                }
                if need_redraw && let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            _ => {}
        }
    }
}

fn parse_drawer_accent(hex: Option<&str>, fallback: Color32) -> Color32 {
    if let Some(s) = hex {
        let h = s.trim().trim_start_matches('#');
        if h.len() == 6
            && let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&h[0..2], 16),
                u8::from_str_radix(&h[2..4], 16),
                u8::from_str_radix(&h[4..6], 16),
            )
        {
            return Color32::from_rgb(r, g, b);
        }
    }
    fallback
}

fn build_markdown_inline_job(text: &str, size: f32, base_color: Color32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};

    let mut job = LayoutJob::default();
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut plain_buf = String::new();
    // 太字は本文色より一段強く: 暗色テーマでは白、明色テーマでは黒
    let strong_color =
        if base_color.r() as u16 + base_color.g() as u16 + base_color.b() as u16 > 384 {
            Color32::WHITE
        } else {
            Color32::BLACK
        };

    let flush_plain = |buf: &mut String, job: &mut LayoutJob| {
        if !buf.is_empty() {
            job.append(
                buf,
                0.0,
                TextFormat {
                    font_id: FontId::new(size, FontFamily::Proportional),
                    color: base_color,
                    ..Default::default()
                },
            );
            buf.clear();
        }
    };

    while i < len {
        // Inline code: `...`
        if chars[i] == '`'
            && let Some(end_offset) = chars[i + 1..].iter().position(|&c| c == '`')
        {
            flush_plain(&mut plain_buf, &mut job);
            let code_str: String = chars[i + 1..i + 1 + end_offset].iter().collect();
            job.append(
                &code_str,
                0.0,
                TextFormat {
                    font_id: FontId::new((size - 1.0).max(11.0), FontFamily::Monospace),
                    color: Color32::from_rgb(0xff, 0x9e, 0x64),
                    background: base_color.gamma_multiply(0.15),
                    ..Default::default()
                },
            );
            i += end_offset + 2;
            continue;
        }

        // Bold: **...**
        if i + 1 < len && chars[i] == '*' && chars[i + 1] == '*' {
            let rest = &chars[i + 2..];
            if let Some(end_offset) = rest.windows(2).position(|w| w[0] == '*' && w[1] == '*') {
                flush_plain(&mut plain_buf, &mut job);
                let bold_str: String = rest[..end_offset].iter().collect();
                job.append(
                    &bold_str,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(size + 0.5, FontFamily::Proportional),
                        color: strong_color,
                        ..Default::default()
                    },
                );
                i += end_offset + 4;
                continue;
            }
        }

        // Strikethrough: ~~...~~
        if i + 1 < len && chars[i] == '~' && chars[i + 1] == '~' {
            let rest = &chars[i + 2..];
            if let Some(end_offset) = rest.windows(2).position(|w| w[0] == '~' && w[1] == '~') {
                flush_plain(&mut plain_buf, &mut job);
                let strike_str: String = rest[..end_offset].iter().collect();
                job.append(
                    &strike_str,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(size, FontFamily::Proportional),
                        color: base_color.gamma_multiply(0.6),
                        strikethrough: Stroke::new(1.0, base_color.gamma_multiply(0.75)),
                        ..Default::default()
                    },
                );
                i += end_offset + 4;
                continue;
            }
        }

        // Link: [label](url)
        if chars[i] == '['
            && let Some(close_br) = chars[i + 1..].iter().position(|&c| c == ']')
        {
            let after_br = i + 1 + close_br + 1;
            if after_br < len
                && chars[after_br] == '('
                && let Some(close_par) = chars[after_br + 1..].iter().position(|&c| c == ')')
            {
                flush_plain(&mut plain_buf, &mut job);
                let label_str: String = chars[i + 1..i + 1 + close_br].iter().collect();
                job.append(
                    &label_str,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(size, FontFamily::Proportional),
                        color: Color32::from_rgb(0x7d, 0xcf, 0xff),
                        underline: Stroke::new(1.0, Color32::from_rgb(0x7d, 0xcf, 0xff)),
                        ..Default::default()
                    },
                );
                i = after_br + 1 + close_par + 1;
                continue;
            }
        }

        plain_buf.push(chars[i]);
        i += 1;
    }

    flush_plain(&mut plain_buf, &mut job);
    job
}

fn render_markdown_inline(ui: &mut egui::Ui, text: &str, size: f32, color: Color32) {
    let job = build_markdown_inline_job(text, size, color);
    ui.add(egui::Label::new(job).selectable(true).wrap());
}

fn is_markdown_table_separator(cells: &[&str]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.chars().all(|ch| matches!(ch, '-' | ':'))
        })
}

fn split_markdown_table_row(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed);
    inner.split('|').map(str::trim).collect()
}

fn render_markdown_preview(ui: &mut egui::Ui, markdown: &str, pal: &UiPalette) {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut idx = 0usize;

    // 1. YAML Frontmatter (--- ... ---)
    if lines.first().map(|l| l.trim()) == Some("---")
        && let Some(end_rel) = lines[1..].iter().position(|l| l.trim() == "---")
    {
        let fm_lines = &lines[1..1 + end_rel];
        if !fm_lines.is_empty() {
            egui::Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0, pal.card_active))
                .corner_radius(4.0)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for &fl in fm_lines {
                            let t = fl.trim();
                            if t.is_empty() {
                                continue;
                            }
                            ui.label(
                                egui::RichText::new(t)
                                    .small()
                                    .monospace()
                                    .color(Color32::from_rgb(0x7d, 0xcf, 0xff)),
                            );
                            ui.add_space(6.0);
                        }
                    });
                });
            ui.add_space(6.0);
        }
        idx = 1 + end_rel + 1;
    }

    let body_color = pal.fg;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            ui.add_space(4.0);
            idx += 1;
            continue;
        }

        // Fenced code block: ```lang ... ```
        if let Some(fence_lang) = trimmed.strip_prefix("```") {
            let lang = fence_lang.trim();
            idx += 1;
            let mut code_lines = Vec::new();
            while idx < lines.len() && !lines[idx].trim().starts_with("```") {
                code_lines.push(lines[idx]);
                idx += 1;
            }
            if idx < lines.len() {
                idx += 1;
            }
            let code_text = code_lines.join("\n");
            egui::Frame::new()
                .fill(pal.drawer)
                .stroke(Stroke::new(1.0, pal.card_active))
                .corner_radius(4.0)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if !lang.is_empty() {
                            ui.label(egui::RichText::new(lang).small().strong().color(pal.accent));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(code_text.clone());
                            }
                        });
                    });
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&code_text)
                                .monospace()
                                .size(13.0)
                                .color(Color32::from_rgb(0xc3, 0xe8, 0x8d)),
                        )
                        .selectable(true),
                    );
                });
            ui.add_space(4.0);
            continue;
        }

        // Markdown Table: | ... |
        if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() > 2 {
            let table_start = idx;
            let mut rows: Vec<Vec<&str>> = Vec::new();
            while idx < lines.len() {
                let tl = lines[idx].trim();
                if tl.starts_with('|') && tl.contains('|') {
                    let parsed = split_markdown_table_row(tl);
                    if !is_markdown_table_separator(&parsed) {
                        rows.push(parsed);
                    }
                    idx += 1;
                } else {
                    break;
                }
            }
            if !rows.is_empty() {
                egui::Frame::new()
                    .fill(pal.card)
                    .stroke(Stroke::new(1.0, pal.card_active))
                    .corner_radius(4.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        egui::Grid::new(format!("md_table_{table_start}"))
                            .striped(true)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                for (r_idx, row) in rows.iter().enumerate() {
                                    for cell in row {
                                        let color =
                                            if r_idx == 0 { pal.accent } else { body_color };
                                        let size = if r_idx == 0 { 13.5 } else { 13.0 };
                                        render_markdown_inline(ui, cell, size, color);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                ui.add_space(4.0);
            }
            continue;
        }

        // Horizontal rule
        if matches!(trimmed, "---" | "***" | "___") {
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
            idx += 1;
            continue;
        }

        // Headings
        if let Some(h1) = trimmed.strip_prefix("# ") {
            ui.add_space(6.0);
            render_markdown_inline(ui, h1.trim(), 19.0, pal.accent);
            ui.separator();
            idx += 1;
            continue;
        }
        if let Some(h2) = trimmed.strip_prefix("## ") {
            ui.add_space(6.0);
            render_markdown_inline(ui, h2.trim(), 16.5, pal.accent);
            ui.separator();
            idx += 1;
            continue;
        }
        if let Some(h3) = trimmed.strip_prefix("### ") {
            ui.add_space(4.0);
            render_markdown_inline(ui, h3.trim(), 15.0, Color32::from_rgb(0xbb, 0x9a, 0xf7));
            idx += 1;
            continue;
        }
        if let Some(h4) = trimmed.strip_prefix("#### ") {
            ui.add_space(2.0);
            render_markdown_inline(ui, h4.trim(), 14.0, Color32::from_rgb(0x7d, 0xcf, 0xff));
            idx += 1;
            continue;
        }

        // Blockquote: > ...
        if let Some(quote) = trimmed.strip_prefix('>') {
            let quote_text = quote.trim_start();
            egui::Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0, pal.accent))
                .corner_radius(3.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    render_markdown_inline(ui, quote_text, 13.5, pal.muted);
                });
            idx += 1;
            continue;
        }

        // Checkbox / Bullet / Numbered list
        let leading_spaces = line.chars().take_while(|&c| c == ' ').count();
        let indent_px = (leading_spaces / 2) as f32 * 12.0;

        if let Some(unchecked) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "))
        {
            ui.horizontal_top(|ui| {
                if indent_px > 0.0 {
                    ui.add_space(indent_px);
                }
                ui.label(egui::RichText::new("☐").color(pal.muted).strong());
                render_markdown_inline(ui, unchecked, 13.5, body_color);
            });
            idx += 1;
            continue;
        }
        if let Some(checked) = trimmed
            .strip_prefix("- [x] ")
            .or_else(|| trimmed.strip_prefix("- [X] "))
            .or_else(|| trimmed.strip_prefix("* [x] "))
        {
            ui.horizontal_top(|ui| {
                if indent_px > 0.0 {
                    ui.add_space(indent_px);
                }
                ui.label(
                    egui::RichText::new("☑")
                        .color(Color32::from_rgb(0xc3, 0xe8, 0x8d))
                        .strong(),
                );
                render_markdown_inline(ui, checked, 13.5, pal.muted);
            });
            idx += 1;
            continue;
        }
        if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            ui.horizontal_top(|ui| {
                if indent_px > 0.0 {
                    ui.add_space(indent_px);
                }
                ui.label(egui::RichText::new("•").color(pal.accent).strong());
                render_markdown_inline(ui, bullet, 13.5, body_color);
            });
            idx += 1;
            continue;
        }

        render_markdown_inline(ui, trimmed, 13.5, body_color);
        idx += 1;
    }
}

fn parse_hhmm_minutes(s: &str) -> Option<u16> {
    let (h_str, m_str) = s.trim().split_once(':')?;
    let h: u16 = h_str.trim().parse().ok()?;
    let m: u16 = m_str.trim().parse().ok()?;
    if (h == 24 && m == 0) || (h < 24 && m < 60) {
        Some(h * 60 + m)
    } else {
        None
    }
}

/// カレンダープラグインの `subtitle` 先頭（`"10:00 - 11:30 · ..."` 等）から
/// 1 日の開始時刻・終了時刻（分単位 `0..=1440`）を抽出する。
fn parse_calendar_time_range(subtitle: &str) -> Option<(u16, u16)> {
    let head = subtitle.split(" · ").next()?.trim();
    if head.is_empty() || head.eq_ignore_ascii_case("all day") {
        return None;
    }
    if let Some((start_s, end_s)) = head.split_once('-') {
        let start = parse_hhmm_minutes(start_s)?;
        let raw_end = parse_hhmm_minutes(end_s)?;
        let end = if raw_end <= start {
            1440
        } else {
            raw_end.min(1440)
        };
        Some((start, end.max((start + 15).min(1440))))
    } else {
        let start = parse_hhmm_minutes(head)?;
        Some((start, (start + 30).min(1440)))
    }
}

fn current_local_minutes() -> Option<u16> {
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: isize,
            tm_zone: *const i8,
        }
        unsafe extern "C" {
            fn time(tloc: *mut isize) -> isize;
            fn localtime_r(timep: *const isize, result: *mut Tm) -> *mut Tm;
        }
        let mut now: isize = 0;
        let mut tm = std::mem::MaybeUninit::<Tm>::uninit();
        unsafe {
            time(&mut now);
            if localtime_r(&now, tm.as_mut_ptr()).is_null() {
                return None;
            }
            let tm = tm.assume_init();
            let h = u16::try_from(tm.tm_hour).ok()?;
            let m = u16::try_from(tm.tm_min).ok()?;
            Some((h * 60 + m).min(1440))
        }
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            w_year: u16,
            w_month: u16,
            w_day_of_week: u16,
            w_day: u16,
            w_hour: u16,
            w_minute: u16,
            w_second: u16,
            w_milliseconds: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTime);
        }
        let mut st = std::mem::MaybeUninit::<SystemTime>::uninit();
        unsafe {
            GetLocalTime(st.as_mut_ptr());
            let st = st.assume_init();
            Some((st.w_hour * 60 + st.w_minute).min(1440))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn render_drawer_section_inner(
    ui: &mut egui::Ui,
    section: &DrawerSection,
    global_idx: &mut usize,
    selected_idx: usize,
    scroll_to_selected: bool,
    hovered_idx: Option<usize>,
    show_send_to_pane: bool,
    _open_url_target: &mut Option<String>,
    _preview_url_target: &mut Option<String>,
    preview_body_item: &mut Option<DrawerItem>,
    send_to_pane_text: &mut Option<String>,
    invoke_action_target: &mut Option<(String, Option<String>, Option<String>)>,
    prompt_action_target: &mut Option<(String, Option<String>, String)>,
    mut out_hovered: Option<&mut Option<usize>>,
    mut out_clicked: Option<&mut Option<usize>>,
    mut out_card_anchors: Option<&mut HashMap<usize, Pos2>>,
    pal: &UiPalette,
) {
    let accent = parse_drawer_accent(section.accent.as_deref(), pal.accent);
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(format!("{} ({})", section.title, section.items.len()))
                .strong()
                .color(accent),
        );
        for act in &section.actions {
            if ui.small_button(&act.label).clicked() {
                if act.needs_input {
                    *prompt_action_target = Some((
                        act.id.clone(),
                        Some(section.id.clone()),
                        act.input_placeholder.clone().unwrap_or_default(),
                    ));
                } else {
                    *invoke_action_target = Some((act.id.clone(), Some(section.id.clone()), None));
                }
            }
        }
    });
    if section.items.is_empty() {
        ui.label(egui::RichText::new("  None").small().color(pal.dim));
        return;
    }

    for item in &section.items {
        let item_idx = *global_idx;
        let is_selected = item_idx == selected_idx;
        let is_hovered = hovered_idx == Some(item_idx);
        *global_idx += 1;

        let fill = if is_selected {
            pal.card_active
        } else {
            pal.card
        };
        let stroke = if is_selected {
            Stroke::new(1.5_f32, pal.accent)
        } else if is_hovered {
            Stroke::new(1.2_f32, accent)
        } else {
            Stroke::NONE
        };

        let frame_resp = egui::Frame::new()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(4.0)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !item.subtitle.is_empty() || item.badge.is_some() {
                    ui.horizontal(|ui| {
                        if let Some(badge) = &item.badge
                            && !badge.is_empty()
                        {
                            ui.label(
                                egui::RichText::new(format!("[{badge}]"))
                                    .small()
                                    .strong()
                                    .color(accent),
                            );
                        }
                        if !item.subtitle.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&item.subtitle).small().color(accent),
                                )
                                .truncate(),
                            );
                        }
                    });
                }
                ui.add(
                    egui::Label::new(egui::RichText::new(&item.title).color(pal.fg))
                        .truncate()
                        .selectable(true),
                )
                .on_hover_text(&item.title);
                let has_body = item.body.as_ref().is_some_and(|b| !b.is_empty());
                if has_body || show_send_to_pane || !item.actions.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        if has_body && ui.small_button("View").clicked() {
                            *preview_body_item = Some(item.clone());
                        }
                        if show_send_to_pane && ui.small_button("Send to Pane").clicked() {
                            *send_to_pane_text = Some(format_item_for_pane(item));
                        }
                        for act in &item.actions {
                            if ui.small_button(&act.label).clicked() {
                                if act.needs_input {
                                    *prompt_action_target = Some((
                                        act.id.clone(),
                                        Some(item.id.clone()),
                                        act.input_placeholder.clone().unwrap_or_default(),
                                    ));
                                } else {
                                    *invoke_action_target =
                                        Some((act.id.clone(), Some(item.id.clone()), None));
                                }
                            }
                        }
                    });
                }
            });
        if frame_resp.response.contains_pointer()
            && let Some(h) = out_hovered.as_deref_mut()
        {
            *h = Some(item_idx);
        }
        if let Some(c) = out_clicked.as_deref_mut()
            && frame_resp.response.interact(egui::Sense::click()).clicked()
        {
            *c = Some(item_idx);
        }
        if let Some(anchors) = out_card_anchors.as_deref_mut() {
            let r = frame_resp.response.rect;
            anchors.insert(item_idx, Pos2::new(r.center().x, r.top()));
        }
        if is_selected && scroll_to_selected {
            frame_resp.response.scroll_to_me(None);
        }
        ui.add_space(4.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_drawer_section(
    ui: &mut egui::Ui,
    section: &DrawerSection,
    global_idx: &mut usize,
    selected_idx: usize,
    scroll_to_selected: bool,
    show_send_to_pane: bool,
    open_url_target: &mut Option<String>,
    preview_url_target: &mut Option<String>,
    preview_body_item: &mut Option<DrawerItem>,
    send_to_pane_text: &mut Option<String>,
    invoke_action_target: &mut Option<(String, Option<String>, Option<String>)>,
    prompt_action_target: &mut Option<(String, Option<String>, String)>,
    pal: &UiPalette,
) {
    render_drawer_section_inner(
        ui,
        section,
        global_idx,
        selected_idx,
        scroll_to_selected,
        None,
        show_send_to_pane,
        open_url_target,
        preview_url_target,
        preview_body_item,
        send_to_pane_text,
        invoke_action_target,
        prompt_action_target,
        None,
        None,
        None,
        pal,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_calendar_timeline_pane(
    ui: &mut egui::Ui,
    pane: &mut RightDrawerPane,
    pane_idx: usize,
    show_send_to_pane: bool,
    open_url_target: &mut Option<String>,
    preview_url_target: &mut Option<String>,
    preview_body_item: &mut Option<DrawerItem>,
    send_to_pane_text: &mut Option<String>,
    invoke_action_target: &mut Option<(String, Option<String>, Option<String>)>,
    prompt_action_target: &mut Option<(String, Option<String>, String)>,
    pal: &UiPalette,
) {
    struct TimelineSlot<'a> {
        item_idx: usize,
        start_min: u16,
        end_min: u16,
        color: Color32,
        title: &'a str,
        subtitle: &'a str,
    }

    let mut slots = Vec::new();
    let mut flat_idx = 0usize;
    for section in &pane.snapshot.sections {
        let sec_accent = parse_drawer_accent(section.accent.as_deref(), pal.accent);
        for item in &section.items {
            if let Some((start_min, end_min)) = parse_calendar_time_range(&item.subtitle) {
                let color = match item.badge.as_deref() {
                    Some("NOW") => Color32::from_rgb(0xff, 0x9e, 0x64),
                    Some("DONE") => pal.dim,
                    _ => sec_accent,
                };
                slots.push(TimelineSlot {
                    item_idx: flat_idx,
                    start_min,
                    end_min,
                    color,
                    title: &item.title,
                    subtitle: &item.subtitle,
                });
            }
            flat_idx += 1;
        }
    }

    let full_rect = ui.available_rect_before_wrap();
    let total_h = full_rect.height().max(180.0);
    let timeline_h = 46.0_f32;
    let gap_h = 6.0_f32;
    let cards_h = (total_h - timeline_h - gap_h).max(100.0);

    let mut next_hovered: Option<usize> = None;
    let mut clicked_idx: Option<usize> = None;
    let mut timeline_anchors: HashMap<usize, Pos2> = HashMap::new();
    let mut card_anchors: HashMap<usize, Pos2> = HashMap::new();
    let mut cards_clip_rect = Rect::NOTHING;

    ui.allocate_ui(Vec2::new(full_rect.width(), total_h), |ui| {
        // 上段: 横 24 時間タイムライン 1 本（予定がある区間を太くする）
        let (tl_rect, _) = ui.allocate_exact_size(
            Vec2::new(full_rect.width(), timeline_h),
            egui::Sense::hover(),
        );
        let painter = ui.painter().with_clip_rect(tl_rect);
        let left_x = tl_rect.min.x + 10.0;
        let right_x = (tl_rect.max.x - 10.0).max(left_x + 60.0);
        const TIMELINE_START_MIN: u16 = 9 * 60;
        const TIMELINE_END_MIN: u16 = 20 * 60;
        let x_for_min = |m: u16| -> f32 {
            let clamped = m.clamp(TIMELINE_START_MIN, TIMELINE_END_MIN);
            let t = (clamped - TIMELINE_START_MIN) as f32
                / (TIMELINE_END_MIN - TIMELINE_START_MIN) as f32;
            left_x + (right_x - left_x) * t
        };
        let line_y = tl_rect.min.y + 18.0;

        // 1 本の横ベースライン (09:00 ~ 20:00)
        painter.line_segment(
            [Pos2::new(left_x, line_y), Pos2::new(right_x, line_y)],
            Stroke::new(2.0, pal.dim.linear_multiply(0.55)),
        );

        // 時刻目盛り (09, 10, 12, 14, 16, 18, 20)
        let tick_font = FontId::new(10.0, FontFamily::Monospace);
        for hour in [9u16, 10, 12, 14, 16, 18, 20] {
            let x = x_for_min(hour * 60);
            painter.line_segment(
                [Pos2::new(x, line_y - 4.0), Pos2::new(x, line_y + 4.0)],
                Stroke::new(1.0, pal.dim.linear_multiply(0.6)),
            );
            let align = match hour {
                9 => egui::Align2::LEFT_TOP,
                20 => egui::Align2::RIGHT_TOP,
                _ => egui::Align2::CENTER_TOP,
            };
            painter.text(
                Pos2::new(x, line_y + 8.0),
                align,
                format!("{hour:02}"),
                tick_font.clone(),
                pal.muted,
            );
        }

        // 予定がある時間帯をライン上に太く描画
        for slot in &slots {
            if slot.end_min <= TIMELINE_START_MIN || slot.start_min >= TIMELINE_END_MIN {
                continue;
            }
            let x0 = x_for_min(slot.start_min);
            let x1 = x_for_min(slot.end_min).max(x0 + 7.0);
            let is_hi =
                pane.hovered_item_idx == Some(slot.item_idx) || pane.selected_idx == slot.item_idx;
            let bar_h = if is_hi { 11.0 } else { 7.5 };
            let bar_rect = Rect::from_min_max(
                Pos2::new(x0, line_y - bar_h * 0.5),
                Pos2::new(x1, line_y + bar_h * 0.5),
            );
            painter.rect_filled(bar_rect, 3.0, slot.color);
            if is_hi {
                painter.rect_stroke(
                    bar_rect.expand(1.0),
                    3.5,
                    Stroke::new(1.5, pal.fg),
                    egui::StrokeKind::Outside,
                );
            }
            timeline_anchors.insert(
                slot.item_idx,
                Pos2::new(bar_rect.center().x, bar_rect.bottom()),
            );

            let resp = ui
                .interact(
                    bar_rect.expand(4.0),
                    egui::Id::NULL.with(("cal_slot", pane_idx, slot.item_idx)),
                    egui::Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("{}\n{}", slot.subtitle, slot.title));
            if resp.hovered() {
                next_hovered = Some(slot.item_idx);
            }
            if resp.clicked() {
                clicked_idx = Some(slot.item_idx);
            }
        }

        // 現在時刻インジケータ
        if let Some(now_min) = current_local_minutes()
            && (TIMELINE_START_MIN..=TIMELINE_END_MIN).contains(&now_min)
        {
            let now_x = x_for_min(now_min);
            let now_color = Color32::from_rgb(0xff, 0x75, 0x7f);
            painter.line_segment(
                [
                    Pos2::new(now_x, line_y - 9.0),
                    Pos2::new(now_x, line_y + 7.0),
                ],
                Stroke::new(1.5, now_color),
            );
            painter.circle_filled(Pos2::new(now_x, line_y), 3.0, now_color);
        }

        ui.add_space(gap_h);

        // 下段: 予定カード一覧
        let scroll_out = ui.allocate_ui(Vec2::new(full_rect.width(), cards_h), |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("drawer_pane_scroll", pane_idx))
                .auto_shrink([false, false])
                .max_height(cards_h)
                .show(ui, |ui| {
                    let mut global_idx = 0usize;
                    let mut pane_invoke = None;
                    let mut pane_prompt = None;
                    for section in &pane.snapshot.sections {
                        render_drawer_section_inner(
                            ui,
                            section,
                            &mut global_idx,
                            pane.selected_idx,
                            pane.scroll_to_selected,
                            pane.hovered_item_idx,
                            show_send_to_pane,
                            open_url_target,
                            preview_url_target,
                            preview_body_item,
                            send_to_pane_text,
                            &mut pane_invoke,
                            &mut pane_prompt,
                            Some(&mut next_hovered),
                            Some(&mut clicked_idx),
                            Some(&mut card_anchors),
                            pal,
                        );
                    }
                    if let Some((act_id, item_id, input)) = pane_invoke {
                        *invoke_action_target = Some((act_id, item_id, input));
                    }
                    if let Some((act_id, item_id, ph)) = pane_prompt {
                        *prompt_action_target = Some((act_id, item_id, ph));
                    }
                })
        });
        cards_clip_rect = scroll_out.inner.inner_rect;

        // ホバー中または選択中の予定について、上の横ラインと下の予定カードを紐づける
        let link_idx = next_hovered.or(Some(pane.selected_idx));
        if let Some(idx) = link_idx
            && let (Some(&from), Some(&to)) = (timeline_anchors.get(&idx), card_anchors.get(&idx))
            && cards_clip_rect.y_range().contains(to.y)
        {
            let link_color = pal.accent.linear_multiply(0.85);
            let mid_y = (from.y + to.y) * 0.5;
            let shape = egui::epaint::CubicBezierShape::from_points_stroke(
                [from, Pos2::new(from.x, mid_y), Pos2::new(to.x, mid_y), to],
                false,
                Color32::TRANSPARENT,
                Stroke::new(1.5, link_color),
            );
            ui.painter().add(shape);
            ui.painter().circle_filled(from, 2.5, link_color);
            ui.painter().circle_filled(to, 2.5, link_color);
        }
    });

    if let Some(idx) = clicked_idx {
        pane.selected_idx = idx;
        pane.scroll_to_selected = true;
    } else {
        pane.scroll_to_selected = false;
    }
    pane.hovered_item_idx = next_hovered;
}

#[allow(clippy::too_many_arguments)]
fn render_grid_snapshot(
    painter: &egui::Painter,
    snap: &GridSnapshot,
    rect: &CoreRect,
    pad_x: f32,
    pad_y: f32,
    char_w: f32,
    row_h: f32,
    font_id: &FontId,
    is_focused: bool,
    selection: Option<PaneSelection>,
    theme: &ResolvedTheme,
    cursor: CursorLook,
    hovered_link: Option<&HoveredLink>,
    out_glyphs: &mut Vec<DrawGlyphCell>,
) {
    let sel_range = selection.map(|(_, a, b)| {
        if (a.1, a.0) <= (b.1, b.0) {
            (a, b)
        } else {
            (b, a)
        }
    });
    // セルの色は番号・既定色のまま届くので、ここで今のテーマ（OSC で変えた色を含む）の色に決める
    let theme = &theme.with_overrides(&snap.color_overrides);
    // OSC 11 で背景色を変えたときは、ウィンドウの背景の上からペインを塗る
    if let Some(bg) = snap.color_overrides.bg {
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(rect.x, rect.y),
                Vec2::new(rect.width, rect.height),
            ),
            0.0,
            rgb(bg),
        );
    }
    let cell_bg = |c: usize| snap.cells.get(c).and_then(|cell| theme.cell_colors(cell).1);
    let is_selected = |(row, col): (usize, usize)| {
        sel_range.is_some_and(|(s, e)| (row, col) >= (s.1, s.0) && (row, col) <= (e.1, e.0))
    };
    // cursor-text があるときは Ghostty と同じく、塗りつぶしたカーソルの上に文字をその色で描く
    let (cursor_style, blinking) = cursor.for_pane(&snap.modes);
    // フォーカスの無いペインは Ghostty と同じく枠だけのカーソルにし、点滅もさせない
    let cursor_style = if is_focused {
        cursor_style
    } else {
        CursorStyle::BlockHollow
    };
    let cursor_shown = snap.cursor_visible && (!is_focused || !blinking || cursor.phase_on);
    let solid_cursor =
        cursor_shown && cursor_style == CursorStyle::Block && theme.cursor_text.is_some();

    for row in 0..snap.rows {
        let y = rect.y + pad_y + row as f32 * row_h;
        let row_start = row * snap.cols;
        let mut col = 0;

        while col < snap.cols {
            if snap.cells.get(row_start + col).is_none() {
                break;
            }
            if let Some(bg_rgb) = cell_bg(row_start + col) {
                let mut end_col = col + 1;
                while end_col < snap.cols && cell_bg(row_start + end_col) == Some(bg_rgb) {
                    end_col += 1;
                }
                let bg_rect = Rect::from_min_size(
                    Pos2::new(rect.x + pad_x + col as f32 * char_w, y),
                    Vec2::new((end_col - col) as f32 * char_w, row_h),
                );
                painter.rect_filled(bg_rect, 0.0, rgb(bg_rgb));
                col = end_col;
            } else {
                col += 1;
            }
        }

        let sel_color = theme
            .selection_bg
            .map(rgb)
            .unwrap_or(Color32::from_rgba_unmultiplied(0x3d, 0x59, 0xa1, 120));
        for col in (0..snap.cols).filter(|&col| is_selected((row, col))) {
            let sel_rect = Rect::from_min_size(
                Pos2::new(rect.x + pad_x + col as f32 * char_w, y),
                Vec2::new(char_w, row_h),
            );
            painter.rect_filled(sel_rect, 0.0, sel_color);
        }
        if solid_cursor && row == snap.cursor_row {
            let cursor_rect = Rect::from_min_size(
                Pos2::new(rect.x + pad_x + snap.cursor_col as f32 * char_w, y),
                Vec2::new(char_w, row_h),
            );
            painter.rect_filled(cursor_rect, 0.0, rgb(theme.cursor));
        }

        for col in 0..snap.cols {
            let Some(cell) = snap.cells.get(row_start + col) else {
                break;
            };
            if cell.invisible {
                continue;
            }
            let pos = Pos2::new(rect.x + pad_x + col as f32 * char_w, y);
            let cell_rect = Rect::from_min_size(pos, Vec2::new(char_w, row_h));
            let fg_color = if solid_cursor && (row, col) == (snap.cursor_row, snap.cursor_col) {
                theme.cursor_text.map(rgb)
            } else if is_selected((row, col)) {
                theme.selection_fg.map(rgb)
            } else {
                None
            }
            .unwrap_or_else(|| rgb(theme.cell_colors(cell).0));
            // 薄字は Ghostty の faint-opacity の既定（0.5）と同じく半透明で描く
            let fg_color = if cell.dim {
                fg_color.gamma_multiply(0.5)
            } else {
                fg_color
            };
            // Cmd / Ctrl を押しながら重ねているリンクには下線を引く
            let is_hovered_link = hovered_link.is_some_and(|link| link.contains(row, col));
            let deco = Cell {
                underline: if is_hovered_link {
                    Underline::Single
                } else {
                    cell.underline
                },
                ..*cell
            };
            draw_text_decorations(painter, &deco, cell_rect, font_id.size, fg_color, theme);
            let ch = cell.ch;
            if ch == ' ' || ch == '\0' {
                continue;
            }
            if pos.x >= rect.x + rect.width || pos.y >= rect.y + rect.height {
                continue;
            }
            if is_box_drawing_char(ch) && draw_box_drawing(painter, ch, cell_rect, fg_color) {
                continue;
            }
            let text = if let Some(g) = snap.cell_grapheme(cell) {
                GlyphStr::new(g)
            } else {
                let mut utf8 = [0u8; 4];
                GlyphStr::new(ch.encode_utf8(&mut utf8))
            };
            let is_wide = snap
                .cells
                .get(row_start + col + 1)
                .is_some_and(|next| next.ch == '\0');
            out_glyphs.push(DrawGlyphCell {
                x: pos.x,
                y: pos.y,
                text,
                color: fg_color.to_srgba_unmultiplied(),
                bold: cell.bold,
                italic: cell.italic,
                is_wide,
            });
        }
    }

    if cursor_shown && !solid_cursor {
        let cx = rect.x + pad_x + snap.cursor_col as f32 * char_w;
        let cy = rect.y + pad_y + snap.cursor_row as f32 * row_h;
        let cell = Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(char_w, row_h));
        draw_cursor(painter, cell, cursor_style, font_id.size, theme);
    }
}

/// 設定のカーソルの形と点滅、それに今が点滅の「見える」側か
#[derive(Clone, Copy)]
struct CursorLook {
    style: CursorStyle,
    blink: Option<bool>,
    phase_on: bool,
}

impl CursorLook {
    /// アプリの指定 (DECSCUSR / ?12) を設定より優先して、ペインのカーソルの形と点滅を決める
    fn for_pane(self, modes: &TerminalModes) -> (CursorStyle, bool) {
        let style = modes.cursor_style.unwrap_or(self.style);
        (style, modes.cursor_blink.or(self.blink).unwrap_or(true))
    }
}

/// Ghostty と同じ点滅の間隔
const CURSOR_BLINK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(600);

fn draw_cursor(
    painter: &egui::Painter,
    cell: Rect,
    style: CursorStyle,
    font_size: f32,
    theme: &ResolvedTheme,
) {
    let color = rgb(theme.cursor);
    let thickness = (font_size / 9.0).max(2.0);
    match style {
        // 下の文字が透けて見えるよう半透明で重ねる
        CursorStyle::Block => {
            let [r, g, b] = theme.cursor;
            painter.rect_filled(cell, 0.0, Color32::from_rgba_unmultiplied(r, g, b, 160));
        }
        CursorStyle::BlockHollow => {
            painter.rect_stroke(cell, 0.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
        }
        CursorStyle::Bar => {
            let bar = Rect::from_min_size(cell.min, Vec2::new(thickness, cell.height()));
            painter.rect_filled(bar, 0.0, color);
        }
        // 文字の下線と同じ高さに引く
        CursorStyle::Underline => {
            let y = (cell.top() + font_size * 1.05).min(cell.bottom() - thickness);
            let line = Rect::from_min_size(
                Pos2::new(cell.left(), y),
                Vec2::new(cell.width(), thickness),
            );
            painter.rect_filled(line, 0.0, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_ime_preedit(
    painter: &egui::Painter,
    snap: &GridSnapshot,
    rect: &CoreRect,
    pad_x: f32,
    pad_y: f32,
    char_w: f32,
    row_h: f32,
    font_id: &FontId,
    theme: &term_core::config::ResolvedTheme,
    preedit: Option<&(String, Option<(usize, usize)>)>,
) -> Rect {
    let cx = rect.x + pad_x + snap.cursor_col as f32 * char_w;
    let cy = rect.y + pad_y + snap.cursor_row as f32 * row_h;
    let base_rect = Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(char_w, row_h));

    let Some((text, cursor_range)) = preedit else {
        return base_rect;
    };
    if text.is_empty() {
        return base_rect;
    }

    let fg = Color32::from_rgb(theme.fg[0], theme.fg[1], theme.fg[2]);
    let bg = Color32::from_rgb(theme.bg[0], theme.bg[1], theme.bg[2]);
    let accent = Color32::from_rgb(theme.accent[0], theme.accent[1], theme.accent[2]);

    let galley = painter.layout_no_wrap(text.clone(), font_id.clone(), fg);
    let text_w = galley.size().x.max(char_w);
    let box_rect = Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(text_w, row_h));

    // 未確定文字列の背景を塗りつぶし、下線とテキストを描画する
    painter.rect_filled(box_rect, 0.0, bg);
    painter.galley(Pos2::new(cx, cy), galley, fg);

    let underline_y = cy + row_h - 1.5;
    painter.line_segment(
        [
            Pos2::new(cx, underline_y),
            Pos2::new(cx + text_w, underline_y),
        ],
        Stroke::new(1.5, accent),
    );

    // 変換カーソル／選択範囲の強調表示
    let ime_x = if let Some((start, end)) = cursor_range {
        let prefix = text.get(..*start).unwrap_or("");
        let prefix_w = if prefix.is_empty() {
            0.0
        } else {
            painter
                .layout_no_wrap(prefix.to_string(), font_id.clone(), fg)
                .size()
                .x
        };
        if end > start
            && let Some(seg) = text.get(*start..*end)
        {
            let seg_w = painter
                .layout_no_wrap(seg.to_string(), font_id.clone(), fg)
                .size()
                .x
                .max(2.0);
            painter.line_segment(
                [
                    Pos2::new(cx + prefix_w, underline_y),
                    Pos2::new(cx + prefix_w + seg_w, underline_y),
                ],
                Stroke::new(2.5, fg),
            );
        } else {
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(cx + prefix_w, cy), Vec2::new(2.0, row_h)),
                0.0,
                accent,
            );
        }
        cx + prefix_w
    } else {
        cx + text_w
    };

    Rect::from_min_size(Pos2::new(ime_x, cy), Vec2::new(char_w, row_h))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenameTarget {
    Tab { ws_idx: usize, tab_idx: usize },
    Pane(PaneId),
}

fn filtered_floating_plugin_items(
    snapshot: &DrawerSnapshot,
    query: &str,
) -> Vec<(String, DrawerItem)> {
    let q = query.trim().to_lowercase();
    let mut out = Vec::new();
    for sec in &snapshot.sections {
        for item in &sec.items {
            if !q.is_empty() {
                let hay = format!(
                    "{} {} {} {}",
                    sec.title,
                    item.title,
                    item.subtitle,
                    item.badge.as_deref().unwrap_or("")
                )
                .to_lowercase();
                if !hay.contains(&q) {
                    continue;
                }
            }
            out.push((sec.title.clone(), item.clone()));
        }
    }
    out
}

fn agent_status_color(status: AgentStatus) -> Color32 {
    match status {
        AgentStatus::Ask => Color32::from_rgb(0xff, 0x9e, 0x64),
        AgentStatus::Running => Color32::from_rgb(0x7d, 0xcf, 0xff),
        AgentStatus::Waiting => Color32::from_rgb(0xff, 0xc7, 0x77),
        AgentStatus::Done => Color32::from_rgb(0xc3, 0xe8, 0x8d),
    }
}

/// タブに付ける印: タブ内のエージェントで一番急ぐ状態（Ask > Done > Running）。待機中だけなら付けない
fn tab_agent_badge(statuses: impl Iterator<Item = AgentStatus>) -> Option<AgentStatus> {
    statuses
        .filter(|s| *s != AgentStatus::Waiting)
        .min_by_key(|s| match s {
            AgentStatus::Ask => 0,
            AgentStatus::Done => 1,
            _ => 2,
        })
}

fn clear_unseen_done_if_watching(
    watching: bool,
    pane_id: PaneId,
    prev: &PaneAgentState,
    agent_unseen_done: &mut std::collections::HashSet<PaneId>,
    agent_notified_at: &mut HashMap<(PaneId, AgentNotice), std::time::Instant>,
) -> PaneAgentState {
    let mut st = prev.clone();
    if watching {
        agent_notified_at.retain(|(pid, _), _| *pid != pane_id);
        if agent_unseen_done.remove(&pane_id) && st.status == AgentStatus::Done {
            st.status = AgentStatus::Waiting;
        }
    }
    st
}

/// 出力が止まった Running はグレース切れで Waiting へ移る（子プロセスが動いていれば Running のまま）ため、
/// grid が変わっていなくても判定し直す
fn agent_needs_time_rescan(prev: Option<&PaneAgentState>, now_ms: u64) -> bool {
    let grace_ms = term_core::agent::AGENT_RUNNING_GRACE.as_millis() as u64;
    prev.is_some_and(|st| {
        st.status == AgentStatus::Running && now_ms >= st.last_changed_ms.saturating_add(grace_ms)
    })
}

/// コマンドパレットで選んだときにすること
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaletteCommand {
    Run(Action),
    Jump(usize, usize, PaneId),
    Theme(&'static str),
}

#[derive(Debug, Clone)]
struct PaletteItem {
    label: String,
    command: PaletteCommand,
}

/// パレットの候補: 操作・ワークスペース・タブ・ペイン（タブ内に複数あるときだけ）・テーマ
fn palette_items(manager: &WorkspaceManager) -> Vec<PaletteItem> {
    let item = |label: String, command| PaletteItem { label, command };
    let mut items: Vec<PaletteItem> = [
        ("Split Right", Action::SplitRight),
        ("Split Down", Action::SplitDown),
        ("New Tab", Action::NewTab),
        ("New Workspace", Action::NewWorkspace),
        ("Reload Config", Action::ReloadConfig),
        ("Toggle Right Drawer", Action::ToggleRightDrawer),
        ("Toggle Floating Browser", Action::ToggleFloatingBrowser),
    ]
    .into_iter()
    .map(|(label, action)| item(label.to_string(), PaletteCommand::Run(action)))
    .collect();
    for (ws_idx, ws) in manager.workspaces.iter().enumerate() {
        if let Some(tab) = ws.tabs.get(ws.active_tab) {
            items.push(item(
                format!("Workspace: {}", ws.name),
                PaletteCommand::Jump(ws_idx, ws.active_tab, tab.focused_pane),
            ));
        }
        for (tab_idx, tab) in ws.tabs.iter().enumerate() {
            let tab_label = tab
                .name
                .clone()
                .unwrap_or_else(|| format!("Tab {}", tab_idx + 1));
            items.push(item(
                format!("Tab: {} / {tab_label}", ws.name),
                PaletteCommand::Jump(ws_idx, tab_idx, tab.focused_pane),
            ));
            let panes = tab.all_panes();
            if panes.len() < 2 {
                continue;
            }
            for pane_id in panes {
                let num = manager
                    .workspace_pane_number(ws_idx, pane_id)
                    .unwrap_or_default();
                let pane_label = match manager.pane_name(pane_id) {
                    Some(name) => format!("{name} (Pane {num})"),
                    None => format!("Pane {num}"),
                };
                items.push(item(
                    format!("Pane: {} / {tab_label} / {pane_label}", ws.name),
                    PaletteCommand::Jump(ws_idx, tab_idx, pane_id),
                ));
            }
        }
    }
    items.extend(
        THEME_PRESETS
            .iter()
            .map(|name| item(format!("Theme: {name}"), PaletteCommand::Theme(name))),
    );
    items
}

/// あいまい一致: query の文字（空白は無視）が順番どおりに現れれば点数を返す。語頭・連続の一致ほど高い
fn fuzzy_score(hay: &str, query: &str) -> Option<i32> {
    let hay: Vec<char> = hay.to_lowercase().chars().collect();
    let mut score = 0;
    let mut pos = 0;
    let mut prev: Option<usize> = None;
    for qc in query.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let i = pos + hay.get(pos..)?.iter().position(|&c| c == qc)?;
        score += 1;
        if i == 0 || !hay[i - 1].is_alphanumeric() {
            score += 8;
        }
        if prev.is_some_and(|p| p + 1 == i) {
            score += 5;
        }
        score -= (i - pos).min(5) as i32;
        prev = Some(i);
        pos = i + 1;
    }
    Some(score)
}

/// query に一致する候補を点数の高い順に返す（同点は元の並び順。空の query なら全部）
fn filter_palette(items: Vec<PaletteItem>, query: &str) -> Vec<PaletteItem> {
    let mut scored: Vec<(i32, PaletteItem)> = items
        .into_iter()
        .filter_map(|it| Some((fuzzy_score(&it.label, query)?, it)))
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, it)| it).collect()
}

#[derive(Debug, Clone)]
struct GoToItem {
    ws_idx: usize,
    ws_name: String,
    tab_idx: usize,
    tab_name: Option<String>,
    pane_id: PaneId,
    /// ワークスペース内の表示番号（`Pane N` の N）
    pane_number: usize,
    pane_name: Option<String>,
    is_focused: bool,
}

fn filtered_go_to_items(manager: &WorkspaceManager, query: &str) -> Vec<GoToItem> {
    let q = query.trim().to_lowercase();
    let mut items = Vec::new();
    for (ws_idx, ws) in manager.workspaces.iter().enumerate() {
        let mut pane_number = 0;
        for (tab_idx, tab) in ws.tabs.iter().enumerate() {
            for pane_id in tab.all_panes() {
                // Workspace::all_panes と同じタブ順・ペイン順の連番
                pane_number += 1;
                let pane_name = manager.pane_name(pane_id).map(str::to_string);
                if !q.is_empty() {
                    let hay = format!(
                        "{} tab {} {} pane {} {}",
                        ws.name,
                        tab_idx + 1,
                        tab.name.as_deref().unwrap_or(""),
                        pane_number,
                        pane_name.as_deref().unwrap_or(""),
                    )
                    .to_lowercase();
                    if !hay.contains(&q) {
                        continue;
                    }
                }
                items.push(GoToItem {
                    ws_idx,
                    ws_name: ws.name.clone(),
                    tab_idx,
                    tab_name: tab.name.clone(),
                    pane_id,
                    pane_number,
                    pane_name,
                    is_focused: ws_idx == manager.active_workspace
                        && tab_idx == ws.active_tab
                        && pane_id == tab.focused_pane,
                });
            }
        }
    }
    items
}

/// go_to を開いた直後の選択位置（フォーカス中のペイン。無ければ先頭）
fn initial_go_to_selected_idx(items: &[GoToItem]) -> usize {
    items.iter().position(|item| item.is_focused).unwrap_or(0)
}

/// ホバー中のワークスペース／タブから、メイン画面にプレビュー表示すべき `(ws_idx, tab_idx)` を解決する。
/// 現在表示中のワークスペースかつアクティブタブと同じ場合は `None` を返す。
fn resolve_preview_target(
    manager: &WorkspaceManager,
    hovered: Option<(usize, Option<usize>)>,
) -> Option<(usize, usize)> {
    let (ws_idx, opt_tab_idx) = hovered?;
    let ws = manager.workspaces.get(ws_idx)?;
    let tab_idx = opt_tab_idx.unwrap_or(ws.active_tab);
    if tab_idx >= ws.tabs.len() {
        return None;
    }
    if ws_idx == manager.active_workspace && tab_idx == ws.active_tab {
        return None;
    }
    Some((ws_idx, tab_idx))
}

/// ホバー中または選択中のワークスペース／タブから、プレビュー候補を決定する。
/// マウスホバーを最優先し、続いて GoTo モーダル、左ドロワー選択モードの順にフォールバックする。
fn select_effective_preview_hover(
    hovered_ws_preview: Option<(usize, Option<usize>)>,
    go_to_open: bool,
    hovered_go_to_preview: Option<(usize, Option<usize>)>,
    go_to_selected_target: Option<(usize, Option<usize>)>,
    left_drawer_selecting: bool,
    left_selected: usize,
) -> Option<(usize, Option<usize>)> {
    hovered_ws_preview
        .or_else(|| {
            if go_to_open {
                hovered_go_to_preview.or(go_to_selected_target)
            } else {
                None
            }
        })
        .or_else(|| left_drawer_selecting.then_some((left_selected, None)))
}

/// egui は最後のポインタ座標を保持し続けるため、ウィンドウ外・非フォーカス時のホバーはプレビューに使わない
fn hover_preview_allowed(cursor_in_window: bool, window_focused: bool) -> bool {
    cursor_in_window && window_focused
}

/// ワークスペース／GoTo のホバープレビューを消し、どちらかが立っていたら true（再描画が必要）
fn clear_hover_previews(
    hovered_ws_preview: &mut Option<(usize, Option<usize>)>,
    hovered_go_to_preview: &mut Option<(usize, Option<usize>)>,
) -> bool {
    hovered_ws_preview.take().is_some() | hovered_go_to_preview.take().is_some()
}

fn parse_global_hotkey(spec: &str) -> Option<HotKey> {
    let first = spec.split(',').map(str::trim).find(|s| !s.is_empty())?;
    let trimmed = first
        .strip_prefix("global:")
        .or_else(|| first.strip_prefix("GLOBAL:"))
        .unwrap_or(first)
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut mods = HotKeyModifiers::empty();
    let mut key_part: Option<&str> = None;
    for token in trimmed.split('+') {
        let t = token.trim().to_ascii_lowercase();
        match t.as_str() {
            "ctrl" | "control" => mods |= HotKeyModifiers::CONTROL,
            "alt" | "option" => mods |= HotKeyModifiers::ALT,
            "shift" => mods |= HotKeyModifiers::SHIFT,
            "cmd" | "super" | "logo" | "meta" => mods |= HotKeyModifiers::META,
            _ => key_part = Some(token.trim()),
        }
    }

    let code = match key_part?.to_ascii_lowercase().as_str() {
        "a" => HotKeyCode::KeyA,
        "b" => HotKeyCode::KeyB,
        "c" => HotKeyCode::KeyC,
        "d" => HotKeyCode::KeyD,
        "e" => HotKeyCode::KeyE,
        "f" => HotKeyCode::KeyF,
        "g" => HotKeyCode::KeyG,
        "h" => HotKeyCode::KeyH,
        "i" => HotKeyCode::KeyI,
        "j" => HotKeyCode::KeyJ,
        "k" => HotKeyCode::KeyK,
        "l" => HotKeyCode::KeyL,
        "m" => HotKeyCode::KeyM,
        "n" => HotKeyCode::KeyN,
        "o" => HotKeyCode::KeyO,
        "p" => HotKeyCode::KeyP,
        "q" => HotKeyCode::KeyQ,
        "r" => HotKeyCode::KeyR,
        "s" => HotKeyCode::KeyS,
        "t" => HotKeyCode::KeyT,
        "u" => HotKeyCode::KeyU,
        "v" => HotKeyCode::KeyV,
        "w" => HotKeyCode::KeyW,
        "x" => HotKeyCode::KeyX,
        "y" => HotKeyCode::KeyY,
        "z" => HotKeyCode::KeyZ,
        "0" => HotKeyCode::Digit0,
        "1" => HotKeyCode::Digit1,
        "2" => HotKeyCode::Digit2,
        "3" => HotKeyCode::Digit3,
        "4" => HotKeyCode::Digit4,
        "5" => HotKeyCode::Digit5,
        "6" => HotKeyCode::Digit6,
        "7" => HotKeyCode::Digit7,
        "8" => HotKeyCode::Digit8,
        "9" => HotKeyCode::Digit9,
        "space" => HotKeyCode::Space,
        "enter" | "return" => HotKeyCode::Enter,
        "tab" => HotKeyCode::Tab,
        "escape" | "esc" => HotKeyCode::Escape,
        "backspace" => HotKeyCode::Backspace,
        "backquote" | "`" => HotKeyCode::Backquote,
        "comma" | "," => HotKeyCode::Comma,
        "period" | "." => HotKeyCode::Period,
        "minus" | "-" => HotKeyCode::Minus,
        "equal" | "=" => HotKeyCode::Equal,
        "slash" | "/" => HotKeyCode::Slash,
        "backslash" | "\\" => HotKeyCode::Backslash,
        "semicolon" | ";" => HotKeyCode::Semicolon,
        "quote" | "'" => HotKeyCode::Quote,
        "bracketleft" | "[" => HotKeyCode::BracketLeft,
        "bracketright" | "]" => HotKeyCode::BracketRight,
        "up" => HotKeyCode::ArrowUp,
        "down" => HotKeyCode::ArrowDown,
        "left" => HotKeyCode::ArrowLeft,
        "right" => HotKeyCode::ArrowRight,
        "f1" => HotKeyCode::F1,
        "f2" => HotKeyCode::F2,
        "f3" => HotKeyCode::F3,
        "f4" => HotKeyCode::F4,
        "f5" => HotKeyCode::F5,
        "f6" => HotKeyCode::F6,
        "f7" => HotKeyCode::F7,
        "f8" => HotKeyCode::F8,
        "f9" => HotKeyCode::F9,
        "f10" => HotKeyCode::F10,
        "f11" => HotKeyCode::F11,
        "f12" => HotKeyCode::F12,
        _ => return None,
    };

    Some(HotKey::new((!mods.is_empty()).then_some(mods), code))
}

const FLOATING_BROWSER_TAB_BAR_HEIGHT: f32 = 30.0;
const FLOATING_BROWSER_NAV_HEIGHT: f32 = 38.0;
const FLOATING_BROWSER_TOOLBAR_HEIGHT: f32 =
    FLOATING_BROWSER_TAB_BAR_HEIGHT + FLOATING_BROWSER_NAV_HEIGHT;

fn floating_browser_bounds(
    window_size: (f32, f32),
    position: FloatingTerminalPosition,
    toolbar_height: f32,
) -> (CoreRect, BrowserBounds) {
    let sw = window_size.0.max(100.0);
    let sh = window_size.1.max(100.0);
    let margin_x = 12.0_f32;
    let margin_y = 12.0_f32;
    let (x, y, w, h) = match position {
        FloatingTerminalPosition::Center => {
            let w = (sw * 0.76).clamp(420.0, (sw - 32.0).max(420.0)).min(sw);
            let h = (sh * 0.76).clamp(300.0, (sh - 32.0).max(300.0)).min(sh);
            ((sw - w) * 0.5, (sh - h) * 0.5, w, h)
        }
        FloatingTerminalPosition::Top => {
            let w = (sw - margin_x * 2.0).max(420.0).min(sw);
            let h = (sh * 0.50)
                .clamp(260.0, (sh - margin_y * 2.0).max(260.0))
                .min(sh);
            (
                margin_x.min((sw - w) * 0.5).max(0.0),
                margin_y.min(sh - h).max(0.0),
                w,
                h,
            )
        }
        FloatingTerminalPosition::Bottom => {
            let w = (sw - margin_x * 2.0).max(420.0).min(sw);
            let h = (sh * 0.50)
                .clamp(260.0, (sh - margin_y * 2.0).max(260.0))
                .min(sh);
            (
                margin_x.min((sw - w) * 0.5).max(0.0),
                (sh - margin_y - h).max(0.0),
                w,
                h,
            )
        }
        FloatingTerminalPosition::Left => {
            let w = (sw * 0.48)
                .clamp(380.0, (sw - margin_x * 2.0).max(380.0))
                .min(sw);
            let h = (sh - margin_y * 2.0).max(300.0).min(sh);
            (
                margin_x.min(sw - w).max(0.0),
                margin_y.min(sh - h).max(0.0),
                w,
                h,
            )
        }
        FloatingTerminalPosition::Right => {
            let w = (sw * 0.48)
                .clamp(380.0, (sw - margin_x * 2.0).max(380.0))
                .min(sw);
            let h = (sh - margin_y * 2.0).max(300.0).min(sh);
            (
                (sw - margin_x - w).max(0.0),
                margin_y.min(sh - h).max(0.0),
                w,
                h,
            )
        }
    };
    let frame = CoreRect {
        x,
        y,
        width: w,
        height: h,
    };
    let webview = BrowserBounds {
        x: x as f64,
        y: (y + toolbar_height) as f64,
        width: w.max(100.0) as f64,
        height: (h - toolbar_height).max(100.0) as f64,
    };
    (frame, webview)
}

fn quick_terminal_window_bounds(
    mon_x: f64,
    mon_y: f64,
    mon_w: f64,
    mon_h: f64,
    position: FloatingTerminalPosition,
) -> (f64, f64, f64, f64) {
    match position {
        FloatingTerminalPosition::Top => {
            let w = (mon_w * 0.56).clamp(640.0, (mon_w - 48.0).max(640.0));
            let h = (mon_h * 0.42).clamp(320.0, (mon_h - 96.0).max(320.0));
            (mon_x + (mon_w - w) * 0.5, mon_y + 44.0, w, h)
        }
        FloatingTerminalPosition::Bottom => {
            let w = (mon_w * 0.56).clamp(640.0, (mon_w - 48.0).max(640.0));
            let h = (mon_h * 0.42).clamp(320.0, (mon_h - 96.0).max(320.0));
            (mon_x + (mon_w - w) * 0.5, mon_y + mon_h - h - 24.0, w, h)
        }
        FloatingTerminalPosition::Center => {
            let w = (mon_w * 0.56).clamp(640.0, (mon_w - 48.0).max(640.0));
            let h = (mon_h * 0.48).clamp(320.0, (mon_h - 96.0).max(320.0));
            (mon_x + (mon_w - w) * 0.5, mon_y + (mon_h - h) * 0.5, w, h)
        }
        FloatingTerminalPosition::Left => {
            let w = (mon_w * 0.42).clamp(480.0, (mon_w - 96.0).max(480.0));
            let h = (mon_h * 0.84).clamp(320.0, (mon_h - 64.0).max(320.0));
            (mon_x + 20.0, mon_y + (mon_h - h) * 0.5, w, h)
        }
        FloatingTerminalPosition::Right => {
            let w = (mon_w * 0.42).clamp(480.0, (mon_w - 96.0).max(480.0));
            let h = (mon_h * 0.84).clamp(320.0, (mon_h - 64.0).max(320.0));
            (mon_x + mon_w - w - 20.0, mon_y + (mon_h - h) * 0.5, w, h)
        }
    }
}

fn floating_terminal_rect(screen_rect: Rect, position: FloatingTerminalPosition) -> Rect {
    let sw = screen_rect.width();
    let sh = screen_rect.height();
    let margin_x = 12.0_f32;
    let margin_y = 12.0_f32;
    match position {
        FloatingTerminalPosition::Center => {
            let w = (sw * 0.72).clamp(420.0, (sw - 32.0).max(420.0));
            let h = (sh * 0.68).clamp(260.0, (sh - 32.0).max(260.0));
            Rect::from_center_size(screen_rect.center(), Vec2::new(w, h))
        }
        FloatingTerminalPosition::Top => {
            let w = (sw - margin_x * 2.0).max(420.0);
            let h = (sh * 0.45).clamp(240.0, (sh - margin_y * 2.0).max(240.0));
            Rect::from_min_size(
                Pos2::new(screen_rect.min.x + margin_x, screen_rect.min.y + margin_y),
                Vec2::new(w, h),
            )
        }
        FloatingTerminalPosition::Bottom => {
            let w = (sw - margin_x * 2.0).max(420.0);
            let h = (sh * 0.45).clamp(240.0, (sh - margin_y * 2.0).max(240.0));
            Rect::from_min_size(
                Pos2::new(
                    screen_rect.min.x + margin_x,
                    screen_rect.max.y - margin_y - h,
                ),
                Vec2::new(w, h),
            )
        }
        FloatingTerminalPosition::Left => {
            let w = (sw * 0.45).clamp(360.0, (sw - margin_x * 2.0).max(360.0));
            let h = (sh - margin_y * 2.0).max(260.0);
            Rect::from_min_size(
                Pos2::new(screen_rect.min.x + margin_x, screen_rect.min.y + margin_y),
                Vec2::new(w, h),
            )
        }
        FloatingTerminalPosition::Right => {
            let w = (sw * 0.45).clamp(360.0, (sw - margin_x * 2.0).max(360.0));
            let h = (sh - margin_y * 2.0).max(260.0);
            Rect::from_min_size(
                Pos2::new(
                    screen_rect.max.x - margin_x - w,
                    screen_rect.min.y + margin_y,
                ),
                Vec2::new(w, h),
            )
        }
    }
}

struct TermTextCallback {
    font_size: f32,
    row_h: f32,
    cells: Vec<DrawGlyphCell>,
}

impl egui_wgpu::CallbackTrait for TermTextCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let scale = screen_descriptor.pixels_per_point.max(1.0);
        let screen_size_points = [
            screen_descriptor.size_in_pixels[0] as f32 / scale,
            screen_descriptor.size_in_pixels[1] as f32 / scale,
        ];
        if let Some(renderer) = callback_resources.get_mut::<TermTextRenderer>() {
            renderer.prepare_frame(
                device,
                queue,
                screen_size_points,
                scale,
                self.font_size,
                self.row_h,
                &self.cells,
            );
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let clip = info.clip_rect_in_pixels();
        if clip.width_px <= 0 || clip.height_px <= 0 {
            return;
        }
        // egui_wgpu が viewport を panel_rect に狭めるため、全画面論理座標系と一致するよう戻す
        let full_w = info.screen_size_px[0] as f32;
        let full_h = info.screen_size_px[1] as f32;
        if full_w > 0.0 && full_h > 0.0 {
            render_pass.set_viewport(0.0, 0.0, full_w, full_h, 0.0, 1.0);
        }
        render_pass.set_scissor_rect(
            clip.left_px.max(0) as u32,
            clip.top_px.max(0) as u32,
            clip.width_px as u32,
            clip.height_px as u32,
        );
        if let Some(renderer) = callback_resources.get::<TermTextRenderer>() {
            renderer.paint_last(render_pass);
        }
    }
}

/// 下線・取り消し線・上線を引く。空白のセルにも引く
fn draw_text_decorations(
    painter: &egui::Painter,
    cell: &Cell,
    cell_rect: Rect,
    font_size: f32,
    fg: Color32,
    theme: &ResolvedTheme,
) {
    let width = (font_size / 14.0).max(1.0);
    let (left, right) = (cell_rect.left(), cell_rect.right());
    let hline = |y: f32, color: Color32| {
        painter.line_segment(
            [Pos2::new(left, y), Pos2::new(right, y)],
            Stroke::new(width, color),
        );
    };
    // NOTE: 文字は行の上端に合わせて描いているので、線の高さはフォントの大きさから決める
    let underline_y = (cell_rect.top() + font_size * 1.05).min(cell_rect.bottom() - width);
    if cell.underline != Underline::None {
        let color = theme.color_rgb(cell.underline_color).map(rgb).unwrap_or(fg);
        let ends = [Pos2::new(left, underline_y), Pos2::new(right, underline_y)];
        match cell.underline {
            Underline::Double => {
                hline(underline_y - width, color);
                hline(underline_y + width, color);
            }
            // 隣のセルと波がつながるよう、セルの両端は線の高さにそろえる
            Underline::Curly => {
                let amp = width * 1.5;
                let points = [0.0, -amp, 0.0, amp, 0.0]
                    .iter()
                    .enumerate()
                    .map(|(k, dy)| {
                        Pos2::new(left + (right - left) * k as f32 / 4.0, underline_y + dy)
                    })
                    .collect();
                painter.add(egui::Shape::line(points, Stroke::new(width, color)));
            }
            Underline::Dotted => painter.extend(egui::Shape::dotted_line(
                &ends,
                color,
                width * 2.5,
                width * 0.6,
            )),
            Underline::Dashed => painter.extend(egui::Shape::dashed_line(
                &ends,
                Stroke::new(width, color),
                width * 3.0,
                width * 2.0,
            )),
            _ => hline(underline_y, color),
        }
    }
    if cell.strikethrough {
        hline(cell_rect.top() + font_size * 0.6, fg);
    }
    if cell.overline {
        hline(cell_rect.top() + width / 2.0, fg);
    }
}

fn is_box_drawing_char(ch: char) -> bool {
    matches!(
        ch,
        '│' | '┃'
            | '─'
            | '━'
            | '┌'
            | '╭'
            | '┐'
            | '╮'
            | '└'
            | '╰'
            | '┘'
            | '╯'
            | '├'
            | '┤'
            | '┬'
            | '┴'
            | '┼'
            | '\u{e0b4}'
            | '\u{e0b6}'
    )
}

/// 罫線文字（Box Drawing）はフォントに任せずセル全幅・全高で直接描画して隙間をなくす
fn draw_box_drawing(painter: &egui::Painter, ch: char, rect: Rect, color: Color32) -> bool {
    let cx = rect.center().x.round();
    let cy = rect.center().y.round();
    let t = 1.5_f32;
    let ht = t * 0.5;
    let bt = 2.5_f32;
    let hbt = bt * 0.5;

    let v_full = Rect::from_min_max(
        Pos2::new(cx - ht, rect.top()),
        Pos2::new(cx + ht, rect.bottom()),
    );
    let h_full = Rect::from_min_max(
        Pos2::new(rect.left(), cy - ht),
        Pos2::new(rect.right(), cy + ht),
    );
    let v_up = Rect::from_min_max(Pos2::new(cx - ht, rect.top()), Pos2::new(cx + ht, cy + ht));
    let v_down = Rect::from_min_max(
        Pos2::new(cx - ht, cy - ht),
        Pos2::new(cx + ht, rect.bottom()),
    );
    let h_left = Rect::from_min_max(Pos2::new(rect.left(), cy - ht), Pos2::new(cx + ht, cy + ht));
    let h_right = Rect::from_min_max(
        Pos2::new(cx - ht, cy - ht),
        Pos2::new(rect.right(), cy + ht),
    );

    match ch {
        '│' => {
            painter.rect_filled(v_full, 0.0, color);
        }
        '┃' => {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(cx - hbt, rect.top()),
                    Pos2::new(cx + hbt, rect.bottom()),
                ),
                0.0,
                color,
            );
        }
        '─' => {
            painter.rect_filled(h_full, 0.0, color);
        }
        '━' => {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(rect.left(), cy - hbt),
                    Pos2::new(rect.right(), cy + hbt),
                ),
                0.0,
                color,
            );
        }
        '┌' | '╭' => {
            painter.rect_filled(v_down, 0.0, color);
            painter.rect_filled(h_right, 0.0, color);
        }
        '┐' | '╮' => {
            painter.rect_filled(v_down, 0.0, color);
            painter.rect_filled(h_left, 0.0, color);
        }
        '└' | '╰' => {
            painter.rect_filled(v_up, 0.0, color);
            painter.rect_filled(h_right, 0.0, color);
        }
        '┘' | '╯' => {
            painter.rect_filled(v_up, 0.0, color);
            painter.rect_filled(h_left, 0.0, color);
        }
        '├' => {
            painter.rect_filled(v_full, 0.0, color);
            painter.rect_filled(h_right, 0.0, color);
        }
        '┤' => {
            painter.rect_filled(v_full, 0.0, color);
            painter.rect_filled(h_left, 0.0, color);
        }
        '┬' => {
            painter.rect_filled(h_full, 0.0, color);
            painter.rect_filled(v_down, 0.0, color);
        }
        '┴' => {
            painter.rect_filled(h_full, 0.0, color);
            painter.rect_filled(v_up, 0.0, color);
        }
        '┼' => {
            painter.rect_filled(v_full, 0.0, color);
            painter.rect_filled(h_full, 0.0, color);
        }
        // Powerline 丸角キャップ (U+E0B6 , U+E0B4 ) をセル全高にピッタリ合わせて描画
        '\u{e0b6}' => {
            let r = (rect.height() * 0.5).min(rect.width()).round() as u8;
            painter.rect_filled(
                rect,
                egui::CornerRadius {
                    nw: r,
                    sw: r,
                    ne: 0,
                    se: 0,
                },
                color,
            );
        }
        '\u{e0b4}' => {
            let r = (rect.height() * 0.5).min(rect.width()).round() as u8;
            painter.rect_filled(
                rect,
                egui::CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: r,
                    se: r,
                },
                color,
            );
        }
        _ => return false,
    }
    true
}

fn save_session_names(path: &std::path::Path, names: &[String]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(names) {
        let _ = std::fs::write(path, json);
    }
}

fn session_file_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return Some(
            PathBuf::from(appdata)
                .join("conductty")
                .join("session.json"),
        );
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/conductty/session.json"))
}

fn load_saved_workspace_names() -> Option<Vec<String>> {
    let path = session_file_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn load_window_icon(size: u32) -> Option<winit::window::Icon> {
    let bytes = include_bytes!("../../../assets/app-icon-256.png");
    let img = image::load_from_memory(bytes).ok()?.resize_exact(
        size,
        size,
        image::imageops::FilterType::Lanczos3,
    );
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    winit::window::Icon::from_rgba(rgba.into_raw(), w, h).ok()
}

/// ペインのベルの回数と、最後の通知（通し番号、タイトル、本文）と、最後に終わったコマンド（通し番号、終了コード、時間）
type PaneSignal = (
    PaneId,
    u64,
    Option<(u64, String, String)>,
    Option<(u64, Option<i32>, std::time::Duration)>,
);

/// 長いコマンドが終わったときの知らせ。終了コードが分からなければ成功として扱う
fn command_finished_message(code: Option<i32>, took: std::time::Duration) -> String {
    let took = format_duration(took);
    match code {
        Some(code) if code != 0 => format!("✕ Command failed (exit {code}) in {took}"),
        _ => format!("✓ Command finished in {took}"),
    }
}

/// 1 分未満は 12.4s、1 時間未満は 2m 05s、それ以上は 1h 02m
fn format_duration(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    match secs {
        // 四捨五入すると 59.96 秒が 60.0s になるので切り捨てる
        0..60 => format!("{secs}.{}s", d.subsec_millis() / 100),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

fn find_pane_location(manager: &WorkspaceManager, pane_id: PaneId) -> Option<(usize, usize)> {
    for (ws_idx, ws) in manager.workspaces.iter().enumerate() {
        for (tab_idx, tab) in ws.tabs.iter().enumerate() {
            if tab.contains_pane(pane_id) {
                return Some((ws_idx, tab_idx));
            }
        }
    }
    None
}

fn play_notification_sound() {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn PlaySoundW(
                psz_sound: *const u8,
                hmod: *mut core::ffi::c_void,
                fdw_sound: u32,
            ) -> i32;
        }
        // SND_SYNC (0x0) | SND_NODEFAULT (0x2) | SND_MEMORY (0x4)
        const SND_FLAGS: u32 = 0x0000_0004 | 0x0000_0002;
        std::thread::spawn(|| {
            let wav = build_chime_wav();
            unsafe {
                let _ = PlaySoundW(wav.as_ptr(), core::ptr::null_mut(), SND_FLAGS);
            }
        });
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("afplay")
            .arg("/System/Library/Sounds/Glass.aiff")
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        // 環境に応じて利用可能なサウンド再生コマンドを試す
        if Command::new("canberra-gtk-play")
            .args(["-i", "message-new-instant"])
            .spawn()
            .is_err()
        {
            let _ = Command::new("paplay")
                .arg("/usr/share/sounds/freedesktop/stereo/complete.oga")
                .spawn();
        }
    }
}

#[cfg(target_os = "windows")]
fn build_chime_wav() -> Vec<u8> {
    const SAMPLE_RATE: u32 = 22_050;
    const DURATION_MS: u32 = 220;
    let total_samples = (SAMPLE_RATE * DURATION_MS / 1000) as usize;
    let data_bytes = (total_samples * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // Mono
    buf.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    buf.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    let half = total_samples / 2;
    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let freq = if i < half { 880.0 } else { 1174.66 };
        let local_t = (i % half) as f32 / half as f32;
        let env = (local_t * 12.0).min(1.0) * (1.0 - local_t).powf(1.5);
        let sample = ((2.0 * std::f32::consts::PI * freq * t).sin() * env * 9000.0) as i16;
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    buf
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkOpenTarget {
    FloatingBrowser,
    RightDrawer,
    ExternalBrowser,
}

fn is_link_modifier_held(is_macos: bool, modifiers: ModifiersState) -> bool {
    if is_macos {
        modifiers.super_key()
    } else {
        modifiers.control_key()
    }
}

fn decide_link_open_target(
    configured: UrlOpenTarget,
    shift_held: bool,
    embedded_browser_enabled: bool,
    supports_embedded_browser: bool,
) -> LinkOpenTarget {
    if shift_held || !embedded_browser_enabled || !supports_embedded_browser {
        return LinkOpenTarget::ExternalBrowser;
    }
    match configured {
        UrlOpenTarget::Floating => LinkOpenTarget::FloatingBrowser,
        UrlOpenTarget::Drawer => LinkOpenTarget::RightDrawer,
        UrlOpenTarget::External => LinkOpenTarget::ExternalBrowser,
    }
}

fn open_url(url: &str) {
    let Ok(safe_url) = validate_http_url(url) else {
        return;
    };

    #[cfg(target_os = "macos")]
    let _ = Command::new("open").args(["--", safe_url]).spawn();

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", safe_url])
            .creation_flags(0x0800_0000)
            .spawn();
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WSL_DISTRO_NAME").is_some() {
            let _ = Command::new("rundll32.exe")
                .args(["url.dll,FileProtocolHandler", safe_url])
                .spawn();
        } else {
            let _ = Command::new("xdg-open").arg(safe_url).spawn();
        }
    }
}

/// `Cica` -> `FiraCode Nerd Font` -> `Fira Code` の順でシステムフォントを探索し、
/// Monospace と Proportional（日本語フォールバック）の両方へ登録する。
fn configure_fonts(ctx: &egui::Context, families: &[String]) {
    let mut fonts = FontDefinitions::default();
    let search_dirs = font_search_dirs();

    let mut loaded_names = Vec::new();
    for family_name in families {
        if let Some(bytes) = find_font_bytes(&search_dirs, family_name) {
            let key = format!("conductty-{family_name}");
            fonts
                .font_data
                .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            loaded_names.push(key);
        }
    }

    // Nerd Font アイコン用フォールバック（FiraCodeNF / SymbolsNerdFont 等）
    for nf_name in ["FiraCodeNF", "SymbolsNerdFont", "NerdFont"] {
        let key = format!("conductty-nf-{nf_name}");
        if let Some(bytes) = find_font_bytes(&search_dirs, nf_name) {
            fonts
                .font_data
                .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            loaded_names.push(key);
        }
    }

    // 日本語 UI（GitHub カードの日本語タイトル等）用にフォールバック日本語フォントも探す
    let mut jp_fallbacks = Vec::new();
    for jp_name in [
        "Cica",
        "NotoSansCJK",
        "NotoSansJP",
        "BIZUDGothic",
        "Meiryo",
        "YuGothic",
        "Hiragino",
    ] {
        let key = format!("conductty-jp-{jp_name}");
        if fonts
            .font_data
            .contains_key(&format!("conductty-{jp_name}"))
        {
            jp_fallbacks.push(format!("conductty-{jp_name}"));
            break;
        }
        if let Some(bytes) = find_font_bytes(&search_dirs, jp_name) {
            fonts
                .font_data
                .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            jp_fallbacks.push(key);
            break;
        }
    }

    if !loaded_names.is_empty()
        && let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace)
    {
        for (idx, name) in loaded_names.into_iter().enumerate() {
            mono.insert(idx, name);
        }
    }

    if !jp_fallbacks.is_empty() {
        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            for name in &jp_fallbacks {
                if !prop.contains(name) {
                    prop.push(name.clone());
                }
            }
        }
        if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
            for name in jp_fallbacks {
                if !mono.contains(&name) {
                    mono.push(name);
                }
            }
        }
    }

    ctx.set_fonts(fonts);
}

fn font_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(&home).join(".local/share/fonts"));
        dirs.push(PathBuf::from(&home).join("Library/Fonts"));
    }
    dirs.push(PathBuf::from("/usr/share/fonts"));
    dirs.push(PathBuf::from("/usr/local/share/fonts"));
    dirs.push(PathBuf::from("/Library/Fonts"));
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local_app_data).join("Microsoft\\Windows\\Fonts"));
    }
    dirs.push(PathBuf::from("/mnt/c/Windows/Fonts"));
    if let Ok(entries) = std::fs::read_dir("/mnt/c/Users") {
        for entry in entries.flatten() {
            let user_fonts = entry.path().join("AppData/Local/Microsoft/Windows/Fonts");
            if user_fonts.is_dir() {
                dirs.push(user_fonts);
            }
        }
    }
    dirs.push(PathBuf::from("C:\\Windows\\Fonts"));
    dirs
}

fn font_candidate_score(fname: &str) -> i32 {
    let mut score = 0;
    if fname.contains("regular") {
        score += 40;
    }
    if fname.contains("mono") {
        score += 15;
    }
    if fname.contains("propo") {
        score -= 100;
    }
    if fname.contains("italic") || fname.contains("oblique") {
        score -= 50;
    }
    if fname.contains("bold")
        || fname.contains("semibold")
        || fname.contains("extrabold")
        || fname.contains("black")
        || fname.contains("heavy")
    {
        score -= 30;
    }
    if fname.contains("light")
        || fname.contains("thin")
        || fname.contains("medium")
        || fname.contains("retina")
    {
        score -= 15;
    }
    if fname.ends_with("vf") {
        score -= 40;
    }
    score
}

fn find_font_bytes(dirs: &[PathBuf], family: &str) -> Option<Vec<u8>> {
    let normalized = family.replace(' ', "").to_lowercase();
    let mut best: Option<(i32, PathBuf)> = None;
    for dir in dirs {
        collect_best_font(dir, &normalized, 0, &mut best);
    }
    let (_, path) = best?;
    std::fs::read(&path).ok()
}

fn collect_best_font(dir: &PathBuf, target: &str, depth: usize, best: &mut Option<(i32, PathBuf)>) {
    if depth > 3 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_best_font(&path, target, depth + 1, best);
        } else if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
            let ext_lower = ext.to_lowercase();
            if ext_lower == "ttf" || ext_lower == "otf" {
                let fname = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .replace([' ', '-', '_'], "")
                    .to_lowercase();
                if fname.contains(target) {
                    let score = font_candidate_score(&fname);
                    let replace = match best {
                        Some((best_score, _)) => score > *best_score,
                        None => true,
                    };
                    if replace {
                        *best = Some((score, path));
                    }
                }
            }
        }
    }
}

fn key_to_core_code(key: &Key, mods: ModifiersState) -> Option<CoreKeyCode> {
    match key {
        Key::Character(s) => {
            let mut chars = s.chars();
            let ch = chars.next()?;
            if ch == ' ' {
                Some(CoreKeyCode::Space)
            } else if ch == '`' {
                Some(CoreKeyCode::Backquote)
            } else if mods.control_key() && ('\x01'..='\x1a').contains(&ch) {
                // Windows winit は Ctrl+文字 を制御文字 (\x01..\x1a) として渡すことがあるため英字に戻す
                let letter = (b'a' + (ch as u8 - 1)) as char;
                Some(CoreKeyCode::Char(letter))
            } else {
                Some(CoreKeyCode::Char(ch))
            }
        }
        Key::Named(NamedKey::Enter) => Some(CoreKeyCode::Enter),
        Key::Named(NamedKey::Escape) => Some(CoreKeyCode::Escape),
        Key::Named(NamedKey::Backspace) => Some(CoreKeyCode::Backspace),
        Key::Named(NamedKey::Tab) => Some(CoreKeyCode::Tab),
        Key::Named(NamedKey::Space) => Some(CoreKeyCode::Space),
        Key::Named(NamedKey::ArrowUp) => Some(CoreKeyCode::Up),
        Key::Named(NamedKey::ArrowDown) => Some(CoreKeyCode::Down),
        Key::Named(NamedKey::ArrowLeft) => Some(CoreKeyCode::Left),
        Key::Named(NamedKey::ArrowRight) => Some(CoreKeyCode::Right),
        Key::Named(NamedKey::Home) => Some(CoreKeyCode::Home),
        Key::Named(NamedKey::End) => Some(CoreKeyCode::End),
        Key::Named(NamedKey::PageUp) => Some(CoreKeyCode::PageUp),
        Key::Named(NamedKey::PageDown) => Some(CoreKeyCode::PageDown),
        Key::Named(NamedKey::Insert) => Some(CoreKeyCode::Insert),
        Key::Named(NamedKey::Delete) => Some(CoreKeyCode::Delete),
        Key::Named(NamedKey::F1) => Some(CoreKeyCode::F(1)),
        Key::Named(NamedKey::F2) => Some(CoreKeyCode::F(2)),
        Key::Named(NamedKey::F3) => Some(CoreKeyCode::F(3)),
        Key::Named(NamedKey::F4) => Some(CoreKeyCode::F(4)),
        Key::Named(NamedKey::F5) => Some(CoreKeyCode::F(5)),
        Key::Named(NamedKey::F6) => Some(CoreKeyCode::F(6)),
        Key::Named(NamedKey::F7) => Some(CoreKeyCode::F(7)),
        Key::Named(NamedKey::F8) => Some(CoreKeyCode::F(8)),
        Key::Named(NamedKey::F9) => Some(CoreKeyCode::F(9)),
        Key::Named(NamedKey::F10) => Some(CoreKeyCode::F(10)),
        Key::Named(NamedKey::F11) => Some(CoreKeyCode::F(11)),
        Key::Named(NamedKey::F12) => Some(CoreKeyCode::F(12)),
        _ => None,
    }
}

fn physical_key_to_core_code(physical_key: PhysicalKey) -> Option<CoreKeyCode> {
    let PhysicalKey::Code(code) = physical_key else {
        return None;
    };
    let ch = match code {
        WinitKeyCode::KeyA => 'a',
        WinitKeyCode::KeyB => 'b',
        WinitKeyCode::KeyC => 'c',
        WinitKeyCode::KeyD => 'd',
        WinitKeyCode::KeyE => 'e',
        WinitKeyCode::KeyF => 'f',
        WinitKeyCode::KeyG => 'g',
        WinitKeyCode::KeyH => 'h',
        WinitKeyCode::KeyI => 'i',
        WinitKeyCode::KeyJ => 'j',
        WinitKeyCode::KeyK => 'k',
        WinitKeyCode::KeyL => 'l',
        WinitKeyCode::KeyM => 'm',
        WinitKeyCode::KeyN => 'n',
        WinitKeyCode::KeyO => 'o',
        WinitKeyCode::KeyP => 'p',
        WinitKeyCode::KeyQ => 'q',
        WinitKeyCode::KeyR => 'r',
        WinitKeyCode::KeyS => 's',
        WinitKeyCode::KeyT => 't',
        WinitKeyCode::KeyU => 'u',
        WinitKeyCode::KeyV => 'v',
        WinitKeyCode::KeyW => 'w',
        WinitKeyCode::KeyX => 'x',
        WinitKeyCode::KeyY => 'y',
        WinitKeyCode::KeyZ => 'z',
        WinitKeyCode::Digit0 => '0',
        WinitKeyCode::Digit1 => '1',
        WinitKeyCode::Digit2 => '2',
        WinitKeyCode::Digit3 => '3',
        WinitKeyCode::Digit4 => '4',
        WinitKeyCode::Digit5 => '5',
        WinitKeyCode::Digit6 => '6',
        WinitKeyCode::Digit7 => '7',
        WinitKeyCode::Digit8 => '8',
        WinitKeyCode::Digit9 => '9',
        WinitKeyCode::Backquote => return Some(CoreKeyCode::Backquote),
        WinitKeyCode::Space => return Some(CoreKeyCode::Space),
        _ => return None,
    };
    Some(CoreKeyCode::Char(ch))
}

fn resolve_core_key_code(
    logical_key: &Key,
    unmodified_key: &Key,
    physical_key: PhysicalKey,
    mods: ModifiersState,
) -> Option<CoreKeyCode> {
    // macOS では Option(Alt)+d が '∂'、Option+Shift+d が 'Î' のように
    // logical_key が特殊文字や Dead キーに変化するため、修飾キー押下時は
    // key_without_modifiers() を優先し、さらに物理キーへフォールバックする。
    let has_shortcut_mod = mods.alt_key() || mods.control_key() || mods.super_key();
    if has_shortcut_mod || matches!(logical_key, Key::Dead(_)) {
        if let Some(code) = key_to_core_code(unmodified_key, mods)
            && !matches!(code, CoreKeyCode::Char(c) if !c.is_ascii())
        {
            return Some(code);
        }
        if let Some(code) = physical_key_to_core_code(physical_key) {
            return Some(code);
        }
    }
    key_to_core_code(logical_key, mods)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoubleTapOutcome {
    PassThrough,
    Consumed,
    Trigger(Action),
}

#[allow(clippy::too_many_arguments)]
fn process_double_tap_key(
    floating_double_ctrl: bool,
    floating_browser_double_alt: bool,
    double_ctrl_detector: &mut DoubleTapDetector,
    double_alt_detector: &mut DoubleTapDetector,
    logical_key: &Key,
    state: ElementState,
    repeat: bool,
    modifiers: ModifiersState,
    now: std::time::Instant,
) -> DoubleTapOutcome {
    match state {
        ElementState::Pressed => {
            if matches!(logical_key, Key::Named(NamedKey::Control)) {
                if floating_browser_double_alt {
                    double_alt_detector.on_other_input();
                }
                if floating_double_ctrl {
                    if !repeat {
                        let other_mods =
                            modifiers.alt_key() || modifiers.shift_key() || modifiers.super_key();
                        double_ctrl_detector.on_press(other_mods);
                    }
                    return DoubleTapOutcome::Consumed;
                }
                return DoubleTapOutcome::PassThrough;
            }
            if matches!(logical_key, Key::Named(NamedKey::Alt)) {
                if floating_double_ctrl {
                    double_ctrl_detector.on_other_input();
                }
                if floating_browser_double_alt {
                    if !repeat {
                        let other_mods = modifiers.control_key()
                            || modifiers.shift_key()
                            || modifiers.super_key();
                        double_alt_detector.on_press(other_mods);
                    }
                    return DoubleTapOutcome::Consumed;
                }
                return DoubleTapOutcome::PassThrough;
            }
            if floating_double_ctrl {
                double_ctrl_detector.on_other_input();
            }
            if floating_browser_double_alt {
                double_alt_detector.on_other_input();
            }
            DoubleTapOutcome::PassThrough
        }
        ElementState::Released => {
            if floating_double_ctrl && matches!(logical_key, Key::Named(NamedKey::Control)) {
                if double_ctrl_detector.on_release(now) {
                    return DoubleTapOutcome::Trigger(Action::ToggleFloatingTerminal);
                }
                return DoubleTapOutcome::Consumed;
            }
            if floating_browser_double_alt && matches!(logical_key, Key::Named(NamedKey::Alt)) {
                if double_alt_detector.on_release(now) {
                    return DoubleTapOutcome::Trigger(Action::ToggleFloatingBrowser);
                }
                return DoubleTapOutcome::Consumed;
            }
            DoubleTapOutcome::PassThrough
        }
    }
}

fn to_core_key_event(event: &WinitKeyEvent, mods: ModifiersState) -> Option<CoreKeyEvent> {
    let unmodified = event.key_without_modifiers();
    let code = resolve_core_key_code(&event.logical_key, &unmodified, event.physical_key, mods)?;

    Some(CoreKeyEvent {
        code,
        mods: Modifiers {
            ctrl: mods.control_key(),
            alt: mods.alt_key(),
            shift: mods.shift_key(),
            logo: mods.super_key(),
        },
        left_alt: mods.alt_key(),
        unshifted: match &unmodified {
            Key::Character(s) => s.chars().next(),
            Key::Named(NamedKey::Space) => Some(' '),
            _ => None,
        },
        base_layout: match physical_key_to_core_code(event.physical_key) {
            Some(CoreKeyCode::Char(c)) => Some(c),
            _ => None,
        },
        kind: match (event.state, event.repeat) {
            (ElementState::Released, _) => KeyEventKind::Release,
            (_, true) => KeyEventKind::Repeat,
            _ => KeyEventKind::Press,
        },
    })
}

fn send_ipc_with_wsl_fallback(
    args: &[String],
    req: &MuxRequest,
    rt: &tokio::runtime::Runtime,
) -> Result<MuxResponse, String> {
    if std::env::var_os("CONDUCTTY_MUX_ADDR").is_some() {
        return rt.block_on(send_request(&mux_server_addr(), req));
    }
    if std::env::var_os("CONDUCTTY_IPC_ADDR").is_some() {
        return rt.block_on(send_request(&ipc_addr(), req));
    }
    if let Ok(resp) = rt.block_on(send_request(&mux_server_addr(), req)) {
        return Ok(resp);
    }
    match rt.block_on(send_request(&ipc_addr(), req)) {
        Ok(resp) => Ok(resp),
        Err(err) if cfg!(target_os = "linux") && std::env::var_os("WSL_DISTRO_NAME").is_some() => {
            // WSL2 上で Windows 版 conductty.exe が動いている場合、PATH 上の Windows 側バイナリへフォワードする
            if let Ok(status) = Command::new("conductty.exe").args(&args[1..]).status() {
                std::process::exit(status.code().unwrap_or(1));
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

fn print_cli_help() {
    println!(
        "conductty CLI subcommands:
  panes | pane list                 List all panes
  spaces | space list               List all spaces (workspaces)
  agents | agent list               List detected AI agents and statuses
  capture <pane_id>                 Print visible text of a pane
  send <pane_id> <text>             Send keys/command to a pane
  broadcast <text>                  Broadcast keys/command to all panes
  split [--right | --down]          Split focused pane
  new-tab                           Create a new tab
  new-space [name]                  Create a new space (workspace)
  focus <pane_id>                   Focus a pane
  rename-tab <name>                 Rename the active tab (empty to reset)
  rename-pane <pane_id> <name>      Rename a pane (empty to reset)
  kill-pane <pane_id>               Close a pane
  kill-space <idx_or_name>          Close a space (except Master Space)
  agent-report [--pane <id>] --status <run|ask|wait|done|clear> [--summary <text>] [--agent <name>]
                                    Report AI agent status (defaults to $CONDUCTTY_PANE_ID)
  integration <install|uninstall> <claude|antigravity> [--path <file>]
                                    Add/remove AI agent hooks in ~/.claude/settings.json or ~/.gemini/config/hooks.json
  theme [list]                      Pick a theme with live preview (plain list when piped)
  theme <name>                      Save theme to config and apply it to running conductty
  update [--check] [--force]        Update conductty from the latest GitHub release
  version | --version | -V          Print version"
    );
}

fn send_cli_action_ok(
    args: &[String],
    req: &MuxRequest,
    rt: &tokio::runtime::Runtime,
    ok_msg: &str,
) -> i32 {
    match send_ipc_with_wsl_fallback(args, req, rt) {
        Ok(MuxResponse::Ok { .. }) | Ok(MuxResponse::State { .. }) => {
            println!("{ok_msg}");
            0
        }
        Ok(MuxResponse::Error { message }) => {
            eprintln!("error: {message}");
            1
        }
        Ok(other) => {
            eprintln!("unexpected response: {other:?}");
            1
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn run_theme_cli(args: &[String], rt: &tokio::runtime::Runtime) -> i32 {
    // `conductty theme Tokyo Night Storm` のように引用符なしの複数語も受け付ける
    let name = args[2..].join(" ");
    let canonical = if name.is_empty() || name == "list" {
        use std::io::IsTerminal;
        let current = AppConfig::load().appearance.theme;
        if !(cfg!(unix) && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
            theme_picker::print_list(&current);
            return 0;
        }
        // ライブプレビュー: conductty 未起動なら接続失敗を無視して色見本だけで操作できる
        let preview = |theme: &str| {
            let req = MuxRequest::SetTheme {
                theme: theme.to_string(),
            };
            let _ = rt.block_on(send_request(&ipc_addr(), &req));
        };
        match theme_picker::run(&current, &preview) {
            Ok(Some(selected)) => selected.to_string(),
            result => {
                preview(&current);
                if let Err(err) = result {
                    eprintln!("error: {err}");
                    return 1;
                }
                println!("theme unchanged: {current}");
                return 0;
            }
        }
    } else {
        let Some((canonical, _)) = find_theme(&name) else {
            eprintln!("error: unknown theme: {name}");
            theme_picker::print_list(&AppConfig::load().appearance.theme);
            return 1;
        };
        canonical
    };
    match AppConfig::save_theme_to_config(&canonical) {
        Ok(path) => println!("saved theme \"{canonical}\" to {}", path.display()),
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    }
    // テーマは GUI 側で描画するため、mux サーバーを経由せず GUI の IPC に直接送る
    let req = MuxRequest::SetTheme { theme: canonical };
    match rt.block_on(send_request(&ipc_addr(), &req)) {
        Ok(MuxResponse::Ok { .. }) => println!("applied to running conductty"),
        Ok(MuxResponse::Error { message }) => {
            eprintln!("warning: running conductty did not apply the theme: {message}")
        }
        Ok(other) => eprintln!("warning: unexpected response: {other:?}"),
        Err(_) => println!("conductty is not running; the theme will be used on next launch"),
    }
    0
}

fn run_cli_subcommand(args: &[String], rt: &tokio::runtime::Runtime) -> Option<i32> {
    let sub = args.get(1)?.as_str();
    let sub2 = args.get(2).map(String::as_str);
    match (sub, sub2) {
        ("help" | "--help" | "-h", _) => {
            print_cli_help();
            Some(0)
        }
        ("version" | "--version" | "-V", _) => {
            updater::print_version();
            Some(0)
        }
        ("update", _) => Some(updater::run(&args[2..])),
        ("theme", _) => Some(run_theme_cli(args, rt)),
        ("panes", _) | ("pane", Some("list")) => {
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListPanes, rt) {
                Ok(MuxResponse::Panes { panes }) => {
                    for p in panes {
                        let mark = if p.focused { " *" } else { "" };
                        let name_suffix = p
                            .name
                            .as_deref()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default();
                        println!(
                            "[{}] {} / Tab {}{}{}",
                            p.pane_id, p.workspace, p.tab_index, name_suffix, mark
                        );
                    }
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("spaces", _) | ("space", Some("list")) => {
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt) {
                Ok(MuxResponse::Spaces { spaces }) => {
                    for s in spaces {
                        let mark = if s.active { " *" } else { "" };
                        println!(
                            "[{}] {} ({} tabs, {} panes){}",
                            s.index, s.name, s.tabs, s.panes, mark
                        );
                    }
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("agents", _) | ("agent", Some("list")) => {
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListAgents, rt) {
                Ok(MuxResponse::Agents { agents }) => {
                    if agents.is_empty() {
                        println!("no active agents detected");
                    } else {
                        for a in agents {
                            println!(
                                "[{}] {} ({}) - {} / Tab {} | {}",
                                a.pane_id, a.kind, a.status, a.workspace, a.tab_index, a.summary
                            );
                        }
                    }
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("capture", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty capture <pane_id>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            match send_ipc_with_wsl_fallback(args, &MuxRequest::CapturePane { pane_id }, rt) {
                Ok(MuxResponse::Captured { text, .. }) => {
                    println!("{text}");
                    Some(0)
                }
                Ok(MuxResponse::Error { message }) => {
                    eprintln!("error: {message}");
                    Some(1)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("split", _) => {
            let kind = match sub2 {
                Some("--down") | Some("-d") | Some("down") => SpawnKind::SplitDown,
                _ => SpawnKind::SplitRight,
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::SpawnPane { kind },
                rt,
                "pane split",
            ))
        }
        ("new-tab", _) => Some(send_cli_action_ok(
            args,
            &MuxRequest::SpawnPane {
                kind: SpawnKind::NewTab,
            },
            rt,
            "created new tab",
        )),
        ("new-space" | "new-workspace", _) => {
            let req = MuxRequest::SpawnPane {
                kind: SpawnKind::NewWorkspace,
            };
            match send_ipc_with_wsl_fallback(args, &req, rt) {
                Ok(MuxResponse::State { manager, .. }) => {
                    let new_idx = manager.workspaces.len().saturating_sub(1);
                    if let Some(name) = args.get(2) {
                        let _ = send_ipc_with_wsl_fallback(
                            args,
                            &MuxRequest::RenameWorkspace {
                                idx: new_idx,
                                name: name.clone(),
                            },
                            rt,
                        );
                    }
                    println!("created space [{new_idx}]");
                    Some(0)
                }
                Ok(MuxResponse::Ok { .. }) => {
                    if let Some(name) = args.get(2)
                        && let Ok(MuxResponse::Spaces { spaces }) =
                            send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt)
                    {
                        let new_idx = spaces.len().saturating_sub(1);
                        let _ = send_ipc_with_wsl_fallback(
                            args,
                            &MuxRequest::RenameWorkspace {
                                idx: new_idx,
                                name: name.clone(),
                            },
                            rt,
                        );
                    }
                    println!("created new space");
                    Some(0)
                }
                Ok(MuxResponse::Error { message }) => {
                    eprintln!("error: {message}");
                    Some(1)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("focus", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty focus <pane_id>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::FocusPane { pane_id },
                rt,
                &format!("focused pane {pane_id}"),
            ))
        }
        ("rename-tab", _) => {
            let name = args.get(2).cloned().unwrap_or_default();
            match send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt) {
                Ok(MuxResponse::Spaces { spaces }) => {
                    let ws_idx = spaces.iter().position(|s| s.active).unwrap_or(0);
                    Some(send_cli_action_ok(
                        args,
                        &MuxRequest::RenameTab {
                            ws_idx,
                            tab_idx: 0,
                            name,
                        },
                        rt,
                        "renamed tab",
                    ))
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("rename-pane", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty rename-pane <pane_id> <name>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            let name = args.get(3).cloned().unwrap_or_default();
            Some(send_cli_action_ok(
                args,
                &MuxRequest::RenamePane { pane_id, name },
                rt,
                &format!("renamed pane {pane_id}"),
            ))
        }
        ("kill-pane", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty kill-pane <pane_id>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::ClosePane { pane_id },
                rt,
                &format!("killed pane {pane_id}"),
            ))
        }
        ("kill-space" | "kill-workspace", _) => {
            let Some(target) = args.get(2) else {
                eprintln!("usage: conductty kill-space <index_or_name>");
                return Some(2);
            };
            let idx = if let Ok(n) = target.parse::<usize>() {
                n
            } else {
                match send_ipc_with_wsl_fallback(args, &MuxRequest::ListSpaces, rt) {
                    Ok(MuxResponse::Spaces { spaces }) => {
                        let Some(found) = spaces
                            .into_iter()
                            .find(|s| s.name.eq_ignore_ascii_case(target))
                        else {
                            eprintln!("space not found: {target}");
                            return Some(1);
                        };
                        found.index
                    }
                    Ok(other) => {
                        eprintln!("unexpected response: {other:?}");
                        return Some(1);
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        return Some(1);
                    }
                }
            };
            Some(send_cli_action_ok(
                args,
                &MuxRequest::CloseWorkspace { idx },
                rt,
                &format!("killed space {idx}"),
            ))
        }
        ("send", _) => {
            let Some(pane_str) = args.get(2) else {
                eprintln!("usage: conductty send <pane_id> <text>");
                return Some(2);
            };
            let Ok(pane_id) = pane_str.parse::<PaneId>() else {
                eprintln!("invalid pane_id: {pane_str}");
                return Some(2);
            };
            let raw_text = args.get(3).map(String::as_str).unwrap_or("");
            let text = raw_text
                .replace("\\r\\n", "\r")
                .replace("\\n", "\r")
                .replace("\\r", "\r")
                .replace('\n', "\r");
            let req = MuxRequest::SendKeys {
                pane_id: Some(pane_id),
                text,
                broadcast: false,
            };
            match send_ipc_with_wsl_fallback(args, &req, rt) {
                Ok(MuxResponse::Ok { delivered_to }) => {
                    println!("sent to {delivered_to} pane(s)");
                    Some(0)
                }
                Ok(MuxResponse::Error { message }) => {
                    eprintln!("error: {message}");
                    Some(1)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("broadcast", _) => {
            let raw_text = args.get(2).map(String::as_str).unwrap_or("");
            let text = raw_text
                .replace("\\r\\n", "\r")
                .replace("\\n", "\r")
                .replace("\\r", "\r")
                .replace('\n', "\r");
            let req = MuxRequest::SendKeys {
                pane_id: None,
                text,
                broadcast: true,
            };
            match send_ipc_with_wsl_fallback(args, &req, rt) {
                Ok(MuxResponse::Ok { delivered_to }) => {
                    println!("broadcast to {delivered_to} pane(s)");
                    Some(0)
                }
                Ok(other) => {
                    eprintln!("unexpected response: {other:?}");
                    Some(1)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        ("agent-report", _) => {
            let env_pane = std::env::var("CONDUCTTY_PANE_ID").ok();
            match agent_integration::parse_agent_report_args(&args[2..], env_pane.as_deref()) {
                Ok((pane_id, state)) => Some(send_cli_action_ok(
                    args,
                    &MuxRequest::AgentReport { pane_id, state },
                    rt,
                    "reported",
                )),
                Err(err) => {
                    eprintln!("error: {err}");
                    Some(2)
                }
            }
        }
        ("integration", Some(action @ ("install" | "uninstall"))) => Some(run_integration_cli(
            action == "install",
            args.get(3).map(String::as_str),
            args.get(4..).unwrap_or(&[]),
        )),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum IntegrationTarget {
    Claude,
    Antigravity,
}

impl IntegrationTarget {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "claude" => Some(Self::Claude),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code hooks",
            Self::Antigravity => "Antigravity CLI hooks",
        }
    }

    fn default_path(self, home: &std::ffi::OsStr) -> PathBuf {
        let root = PathBuf::from(home);
        match self {
            Self::Claude => root.join(".claude").join("settings.json"),
            Self::Antigravity => root.join(".gemini").join("config").join("hooks.json"),
        }
    }
}

/// `conductty integration <install|uninstall> <claude|antigravity> [--path <file>]`
fn run_integration_cli(install: bool, target: Option<&str>, extra_args: &[String]) -> i32 {
    let usage =
        "usage: conductty integration <install|uninstall> <claude|antigravity> [--path <file>]";
    let Some(target) = target.and_then(IntegrationTarget::parse) else {
        eprintln!("{usage}");
        return 2;
    };
    let mut custom_path: Option<PathBuf> = None;
    let mut it = extra_args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--path" => {
                let Some(val) = it.next() else {
                    eprintln!("error: --path requires a value");
                    return 2;
                };
                custom_path = Some(PathBuf::from(val));
            }
            _ => {
                eprintln!("{usage}");
                return 2;
            }
        }
    }
    let path = if let Some(p) = custom_path {
        p
    } else {
        let home = if cfg!(target_os = "windows") {
            std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
        } else {
            std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        };
        let Some(home) = home else {
            eprintln!("error: cannot resolve home directory");
            return 1;
        };
        target.default_path(&home)
    };
    // dotfiles 管理で symlink にしている場合もリンク自体を壊さず実体を書き換える
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let current = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => serde_json::json!({}),
        Ok(text) => match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(err) => {
                eprintln!(
                    "error: {} is not valid JSON ({err}); left unchanged",
                    path.display()
                );
                return 1;
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(err) => {
            eprintln!("error: failed to read {}: {err}", path.display());
            return 1;
        }
    };
    let updated = match (target, install) {
        (IntegrationTarget::Claude, true) => {
            agent_integration::install_claude_hooks(current.clone())
        }
        (IntegrationTarget::Claude, false) => {
            agent_integration::uninstall_claude_hooks(current.clone())
        }
        (IntegrationTarget::Antigravity, true) => {
            agent_integration::install_antigravity_hooks(current.clone())
        }
        (IntegrationTarget::Antigravity, false) => {
            agent_integration::uninstall_antigravity_hooks(current.clone())
        }
    };
    let updated = match updated {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err} ({}); left unchanged", path.display());
            return 1;
        }
    };
    let verb = if install { "installed" } else { "uninstalled" };
    let label = target.label();
    if updated == current {
        println!("{label} already {verb}: {}", path.display());
        return 0;
    }
    let mut text = match serde_json::to_string_pretty(&updated) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };
    text.push('\n');
    // 書き込み途中で壊れないよう、一時ファイルに書いてから置き換える（元の権限は引き継ぐ）
    let tmp = path.with_extension("json.conductty-tmp");
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&tmp, text))
        .and_then(|_| match std::fs::metadata(&path) {
            Ok(meta) => std::fs::set_permissions(&tmp, meta.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("error: failed to write {}: {err}", path.display());
        return 1;
    }
    println!("{label} {verb}: {}", path.display());
    0
}

#[cfg(target_os = "windows")]
fn attach_parent_console_for_cli(args: &[String]) {
    if args.get(1).is_some_and(|s| s != "--mux") {
        unsafe extern "system" {
            fn AttachConsole(dw_process_id: u32) -> i32;
        }
        unsafe {
            let _ = AttachConsole(u32::MAX);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(target_os = "windows")]
    attach_parent_console_for_cli(&args);
    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    if let Some(code) = run_cli_subcommand(&args, &rt) {
        std::process::exit(code);
    }

    let mut config = AppConfig::load();
    if args.iter().any(|a| a == "--mux") {
        config.features.multiplexer_mode = true;
    }
    let theme = config.resolve_theme();
    let router = InputRouter::from_config(&config);
    let left_drawer_mode = config.features.left_drawer_mode;
    let right_drawer_open =
        config.features.right_drawer && config.features.right_drawer_default_open;
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .expect("failed to create event loop");
    let proxy = event_loop.create_proxy();

    let (right_drawer_panes, right_drawer_ratios) = build_right_drawer_panes(&config);
    let mut app = App {
        config,
        theme,
        rt,
        proxy,
        window: None,
        gpu: None,
        egui_ctx: egui::Context::default(),
        egui_state: None,
        manager: WorkspaceManager::new(1),
        panes: HashMap::new(),
        mux_snapshots: HashMap::new(),
        mux_last_sizes: HashMap::new(),
        mux_error: None,
        next_pane_id: 1,
        pane_mode_active: false,
        go_to_open: false,
        go_to_filtering: false,
        go_to_query: String::new(),
        go_to_selected_idx: 0,
        go_to_scroll_pending: false,
        palette_open: false,
        palette_query: String::new(),
        palette_selected_idx: 0,
        floating_plugin_idx: None,
        floating_plugin_snapshot: DrawerSnapshot::default(),
        floating_plugin_filtering: false,
        floating_plugin_query: String::new(),
        floating_plugin_selected_idx: 0,
        review: review::ReviewModalState::default(),
        keybind_hints_open: false,
        keybind_hints_scroll_offset: 0.0,
        keybind_hints_max_scroll: 0.0,
        agent_states: HashMap::new(),
        agent_usage: Vec::new(),
        last_usage_fetch: None,
        usage_fetch_interval: agent_usage::next_usage_fetch_delay(0, false),
        usage_consecutive_errors: 0,
        agent_scan_start: std::time::Instant::now(),
        last_agent_scan: std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap_or_else(std::time::Instant::now),
        agent_scan_deferred: false,
        left_drawer_mode,
        left_drawer_selected_idx: 0,
        hovered_ws_preview: None,
        hovered_go_to_preview: None,
        floating_terminal: None,
        floating_terminal_open: false,
        floating_terminal_rect: None,
        floating_terminal_terminal_rect: None,
        quick_window: None,
        pending_open_quick_window: false,
        review_window: None,
        pending_open_review_window: false,
        double_ctrl_detector: DoubleTapDetector::default(),
        double_alt_detector: DoubleTapDetector::default(),
        global_hotkey_manager: None,
        registered_quick_hotkey: None,
        global_hotkey_handler_installed: false,
        renaming_workspace_idx: None,
        rename_buf: String::new(),
        rename_modal: None,
        ui_ime_composing: false,
        last_ui_ime_commit: None,
        right_drawer_open,
        right_drawer_panes,
        right_drawer_ratios,
        focused_drawer_pane: 0,
        drawer_zoomed: false,
        drawer_cache: HashMap::new(),
        drawer_preview_item: None,
        cursor_pos: Pos2::ZERO,
        cell_size: (10.0, 22.0),
        mouse_sel: MouseSelection::default(),
        wheel_pixel_acc: 0.0,
        wheel_line_acc: 0.0,
        copy_toast: None,
        mouse_button_down: None,
        mouse_last_cell: None,
        focus_reported: None,
        cursor_blink_epoch: std::time::Instant::now(),
        hovered_link: None,
        window_title: "conductty".to_string(),
        clipboard_applied: HashMap::new(),
        keys_sent_to_pty: std::collections::HashSet::new(),
        pane_signals_seen: HashMap::new(),
        bell_pending: std::collections::HashSet::new(),
        last_notification_at: HashMap::new(),
        agent_notified_at: HashMap::new(),
        last_sound_at: None,
        agent_unseen_done: std::collections::HashSet::new(),
        clipboard: arboard::Clipboard::new().ok(),
        browser: None,
        pending_browser_url: None,
        pending_browser_html: None,
        browser_error: None,
        floating_browser_mgr: FloatingBrowserManager::new(),
        floating_browser_open: false,
        floating_browser_url_input: String::new(),
        floating_browser_last_url: String::new(),
        floating_browser_url_focused: false,
        floating_browser_request_url_focus: false,
        floating_browser_clear_url_focus: false,
        floating_browser_error: None,
        pending_floating_browser_loads: Vec::new(),
        kitty_textures: HashMap::new(),
        router,
        modifiers: ModifiersState::empty(),
        suppress_next_ime_commit: false,
        ime_preedit: None,
        last_terminal_area: None,
        pty_dirty: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        window_focused: true,
        cursor_in_window: false,
        window_occluded: false,
        pending_occluded_redraw: false,
        last_redraw_at: std::time::Instant::now(),
        pending_redraw_deadline: None,
        last_agent_grid_gen: HashMap::new(),
    };
    let _ = event_loop.run_app(&mut app);
}

/// キー入力/IME を常に egui へ渡すと Tab でウィジェット間フォーカス移動が起きるため、TextEdit 編集中のみ渡す
fn should_forward_event_to_egui(is_text_editing: bool, event: &WindowEvent) -> bool {
    is_text_editing
        || !matches!(
            event,
            WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_)
        )
}

const AGENT_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

fn should_throttle_agent_scan(elapsed: std::time::Duration) -> bool {
    elapsed < AGENT_SCAN_INTERVAL
}

fn deferred_agent_scan_deadline(
    deferred: bool,
    last_scan: std::time::Instant,
) -> Option<std::time::Instant> {
    if deferred {
        Some(last_scan + AGENT_SCAN_INTERVAL)
    } else {
        None
    }
}

fn notification_due_for_pane(
    last_by_pane: &HashMap<Option<PaneId>, std::time::Instant>,
    pane_id: Option<PaneId>,
    now: std::time::Instant,
) -> bool {
    last_by_pane
        .get(&pane_id)
        .is_none_or(|t| now.duration_since(*t) >= std::time::Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_alert::{
        AGENT_NOTICE_COOLDOWN, agent_alert, agent_notice, agent_notice_due,
        coalesce_agent_notifications,
    };
    use term_core::config::{THEME_PRESETS, resolve_theme_preset};
    use terminal_mouse::should_block_terminal_mouse;

    #[test]
    fn agent_notice_detects_ask_and_finish_transitions() {
        use AgentStatus::*;
        assert_eq!(agent_notice(None, Ask), Some(AgentNotice::Ask));
        assert_eq!(agent_notice(Some(Running), Ask), Some(AgentNotice::Ask));
        assert_eq!(agent_notice(Some(Waiting), Ask), Some(AgentNotice::Ask));
        assert_eq!(agent_notice(Some(Ask), Ask), None);
        assert_eq!(agent_notice(Some(Running), Done), Some(AgentNotice::Done));
        assert_eq!(
            agent_notice(Some(Running), Waiting),
            Some(AgentNotice::Done)
        );
        assert_eq!(agent_notice(Some(Ask), Waiting), Some(AgentNotice::Done));
        assert_eq!(agent_notice(Some(Ask), Running), None);
        assert_eq!(agent_notice(Some(Done), Waiting), None);
        assert_eq!(agent_notice(Some(Waiting), Done), None);
        assert_eq!(agent_notice(None, Running), None);
        assert_eq!(agent_notice(None, Done), None);
    }

    #[test]
    fn agent_notice_cooldown_suppresses_repeats_of_same_kind() {
        let t0 = std::time::Instant::now();
        let soon = t0 + std::time::Duration::from_secs(1);
        assert!(agent_notice_due(None, t0));
        assert!(!agent_notice_due(Some(t0), soon));
        assert!(agent_notice_due(Some(t0), t0 + AGENT_NOTICE_COOLDOWN));
    }

    #[test]
    fn agent_notice_cooldown_suppresses_alternating_ask_and_done() {
        let t0 = std::time::Instant::now();
        let mut notified: HashMap<(PaneId, AgentNotice), std::time::Instant> = HashMap::new();

        // t=0s: Ask fires
        assert!(agent_notice_due(
            notified.get(&(1, AgentNotice::Ask)).copied(),
            t0
        ));
        notified.insert((1, AgentNotice::Ask), t0);

        // t=1s: Done fires once
        let t1 = t0 + std::time::Duration::from_secs(1);
        assert!(agent_notice_due(
            notified.get(&(1, AgentNotice::Done)).copied(),
            t1
        ));
        notified.insert((1, AgentNotice::Done), t1);

        // t=2s, t=3s: Alternating Ask / Done within 30s must be suppressed
        let t2 = t0 + std::time::Duration::from_secs(2);
        let t3 = t0 + std::time::Duration::from_secs(3);
        assert!(!agent_notice_due(
            notified.get(&(1, AgentNotice::Ask)).copied(),
            t2
        ));
        assert!(!agent_notice_due(
            notified.get(&(1, AgentNotice::Done)).copied(),
            t3
        ));

        // After cooldown, Ask is due again
        assert!(agent_notice_due(
            notified.get(&(1, AgentNotice::Ask)).copied(),
            t0 + AGENT_NOTICE_COOLDOWN
        ));
    }

    #[test]
    fn agent_alert_ignores_screen_guessed_transitions() {
        let now = std::time::Instant::now();
        for notice in [AgentNotice::Ask, AgentNotice::Done] {
            // 構造化シグナルなし（structured == false）の Running -> Ask / Waiting では通知もベルも出さない
            assert_eq!(agent_alert(Some(notice), false, false, None, now), None);
            assert_eq!(
                agent_alert(Some(notice), true, false, None, now),
                Some(notice)
            );
        }
        assert_eq!(agent_alert(None, true, false, None, now), None);
    }

    #[test]
    fn agent_alert_never_rings_for_watched_pane_even_on_ask() {
        let now = std::time::Instant::now();
        assert_eq!(
            agent_alert(Some(AgentNotice::Ask), true, true, None, now),
            None
        );
        assert_eq!(
            agent_alert(Some(AgentNotice::Done), true, true, None, now),
            None
        );
    }

    #[test]
    fn agent_alert_applies_cooldown_to_bell_as_well() {
        let t0 = std::time::Instant::now();
        let ask = Some(AgentNotice::Ask);
        assert_eq!(agent_alert(ask, true, false, None, t0), ask);
        assert_eq!(
            agent_alert(
                ask,
                true,
                false,
                Some(t0),
                t0 + std::time::Duration::from_secs(1)
            ),
            None
        );
        assert_eq!(
            agent_alert(ask, true, false, Some(t0), t0 + AGENT_NOTICE_COOLDOWN),
            ask
        );
    }

    #[test]
    fn tab_agent_badge_picks_most_urgent_status() {
        use AgentStatus::*;
        assert_eq!(tab_agent_badge([Running, Ask, Done].into_iter()), Some(Ask));
        assert_eq!(tab_agent_badge([Running, Done].into_iter()), Some(Done));
        assert_eq!(
            tab_agent_badge([Waiting, Running].into_iter()),
            Some(Running)
        );
        assert_eq!(tab_agent_badge([Waiting].into_iter()), None);
        assert_eq!(tab_agent_badge(std::iter::empty()), None);
    }

    #[test]
    fn stalled_running_agent_is_rescanned_after_grace_even_without_grid_change() {
        let mut st = PaneAgentState {
            kind: term_core::agent::AgentKind::ClaudeCode,
            status: AgentStatus::Running,
            summary: String::new(),
            last_hash: 1,
            last_changed_ms: 1000,
            structured: false,
        };
        assert!(!agent_needs_time_rescan(Some(&st), 2000));
        assert!(agent_needs_time_rescan(Some(&st), 3500));
        st.status = AgentStatus::Ask;
        assert!(!agent_needs_time_rescan(Some(&st), 9000));
        assert!(!agent_needs_time_rescan(None, 9000));
    }

    #[test]
    fn clear_unseen_done_transitions_done_to_waiting_only_when_watching() {
        let mut unseen = std::collections::HashSet::from([1]);
        let mut notified = HashMap::from([((1, AgentNotice::Done), std::time::Instant::now())]);
        let done_state = PaneAgentState {
            kind: term_core::agent::AgentKind::ClaudeCode,
            status: AgentStatus::Done,
            summary: "❯ ".to_string(),
            last_hash: 42,
            last_changed_ms: 1000,
            structured: false,
        };

        let still_unseen =
            clear_unseen_done_if_watching(false, 1, &done_state, &mut unseen, &mut notified);
        assert_eq!(still_unseen.status, AgentStatus::Done);
        assert!(unseen.contains(&1));
        assert!(notified.contains_key(&(1, AgentNotice::Done)));

        let watched =
            clear_unseen_done_if_watching(true, 1, &done_state, &mut unseen, &mut notified);
        assert_eq!(watched.status, AgentStatus::Waiting);
        assert!(!unseen.contains(&1));
        assert!(!notified.contains_key(&(1, AgentNotice::Done)));
    }

    #[test]
    fn fuzzy_score_matches_in_order_and_prefers_word_starts() {
        assert_eq!(fuzzy_score("anything", ""), Some(0));
        assert!(fuzzy_score("Split Right", "spr").is_some());
        assert!(fuzzy_score("Split Right", "SPLIT r").is_some());
        assert!(fuzzy_score("Split Right", "rs").is_none());
        assert!(fuzzy_score("Split Right", "xyz").is_none());
        assert!(fuzzy_score("Split Down", "sd") > fuzzy_score("Workspace: dev", "sd"));
    }

    #[test]
    fn palette_lists_targets_and_filters_by_score() {
        let mut mgr = WorkspaceManager::new(1);
        mgr.add_tab(2);
        mgr.active_tab_mut()
            .split_focused(3, SplitDirection::Vertical);
        let items = palette_items(&mgr);
        assert_eq!(filter_palette(items.clone(), "").len(), items.len());
        // ペインはペインが 2 つ以上あるタブの分だけ並べる
        let panes: Vec<_> = items
            .iter()
            .filter(|it| it.label.starts_with("Pane:"))
            .map(|it| it.command.clone())
            .collect();
        assert_eq!(
            panes,
            vec![PaletteCommand::Jump(0, 1, 2), PaletteCommand::Jump(0, 1, 3)]
        );
        assert!(
            items
                .iter()
                .any(|it| it.label.starts_with("Tab: ")
                    && it.command == PaletteCommand::Jump(0, 0, 1))
        );
        assert_eq!(
            filter_palette(items.clone(), "split d")[0].command,
            PaletteCommand::Run(Action::SplitDown)
        );
        assert_eq!(
            filter_palette(items.clone(), "theme dracula")[0].command,
            PaletteCommand::Theme("Dracula")
        );
        assert!(filter_palette(items, "zzzz").is_empty());
    }

    #[test]
    fn command_finished_message_shows_status_and_duration() {
        use std::time::Duration;
        assert_eq!(
            command_finished_message(Some(0), Duration::from_millis(12_460)),
            "✓ Command finished in 12.4s"
        );
        assert_eq!(
            command_finished_message(None, Duration::from_millis(5_000)),
            "✓ Command finished in 5.0s"
        );
        assert_eq!(
            command_finished_message(Some(1), Duration::from_millis(8_200)),
            "✕ Command failed (exit 1) in 8.2s"
        );
        assert_eq!(format_duration(Duration::from_millis(59_960)), "59.9s");
        assert_eq!(format_duration(Duration::from_secs(125)), "2m 05s");
        assert_eq!(format_duration(Duration::from_secs(3_720)), "1h 02m");
    }

    #[test]
    fn egui_receives_key_and_ime_events_only_while_text_editing() {
        // winit の KeyEvent は外部から構築できないため、同じ分岐の Ime で検証する
        let ime = WindowEvent::Ime(winit::event::Ime::Commit("a".into()));
        assert!(!should_forward_event_to_egui(false, &ime));
        assert!(should_forward_event_to_egui(true, &ime));

        let non_key = [
            WindowEvent::ModifiersChanged(winit::event::Modifiers::default()),
            WindowEvent::Resized(winit::dpi::PhysicalSize::new(800, 600)),
            WindowEvent::CursorLeft {
                device_id: winit::event::DeviceId::dummy(),
            },
        ];
        for ev in &non_key {
            assert!(should_forward_event_to_egui(false, ev));
            assert!(should_forward_event_to_egui(true, ev));
        }
    }

    /// 左ドロワーのカード 1 枚を描き、ホバー判定をアプリと同じゲート経由で返す
    fn hover_preview_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        cursor_in_window: bool,
        window_focused: bool,
    ) -> Option<(usize, Option<usize>)> {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events,
            ..Default::default()
        };
        let mut hovered = None;
        let mut output = ctx.run_ui(raw, |ui| {
            let resp = ui.add_sized([200.0, 40.0], egui::Button::new("ws 1"));
            if hover_preview_allowed(cursor_in_window, window_focused) && resp.hovered() {
                hovered = Some((1, None));
            }
        });
        // GPU が無いのでフォントアトラスの差分は捨てる (未適用のまま drop すると egui が panic する)
        output.textures_delta.clear();
        hovered
    }

    #[test]
    fn hover_preview_clears_on_cursor_left_or_focus_lost_and_stays_cleared() {
        let over_card = || vec![egui::Event::PointerMoved(Pos2::new(20.0, 20.0))];
        for (cursor_in_window, window_focused) in [(false, true), (true, false)] {
            let ctx = egui::Context::default();
            // ウィンドウ内で別ワークスペースのカードに重ねるとプレビューが立つ
            let mut hovered_ws_preview = None;
            for _ in 0..2 {
                hovered_ws_preview = hover_preview_frame(&ctx, over_card(), true, true);
            }
            assert_eq!(hovered_ws_preview, Some((1, None)));
            let mut hovered_go_to_preview = Some((1, Some(0)));

            // CursorLeft / Focused(false): 状態をクリア
            assert!(clear_hover_previews(
                &mut hovered_ws_preview,
                &mut hovered_go_to_preview
            ));
            assert_eq!((hovered_ws_preview, hovered_go_to_preview), (None, None));
            assert!(!clear_hover_previews(
                &mut hovered_ws_preview,
                &mut hovered_go_to_preview
            ));

            // egui は古いポインタ座標を保持したまま (PointerGone なし) でも再点灯しない
            for _ in 0..2 {
                hovered_ws_preview =
                    hover_preview_frame(&ctx, Vec::new(), cursor_in_window, window_focused);
                assert_eq!(hovered_ws_preview, None);
            }
            // ゲートが無ければ stale なポインタで再点灯していたことを確認
            assert_eq!(
                hover_preview_frame(&ctx, Vec::new(), true, true),
                Some((1, None))
            );
        }
    }

    struct NoNav;
    impl PerformableContext for NoNav {
        fn can_goto_split(&self, _dir: NavDirection) -> bool {
            false
        }
    }

    #[test]
    fn macos_option_d_and_option_shift_d_trigger_split_actions() {
        let mut router = InputRouter::default();

        // macOS Option+d produces logical_key = "∂", key_without_modifiers = "d"
        let alt_mods = ModifiersState::ALT;
        let code_right = resolve_core_key_code(
            &Key::Character("∂".into()),
            &Key::Character("d".into()),
            PhysicalKey::Code(WinitKeyCode::KeyD),
            alt_mods,
        )
        .unwrap();
        let ev_right = CoreKeyEvent {
            code: code_right,
            mods: Modifiers {
                ctrl: false,
                alt: true,
                shift: false,
                logo: false,
            },
            left_alt: true,
            unshifted: None,
            base_layout: None,
            kind: KeyEventKind::Press,
        };
        assert_eq!(
            router.route(&ev_right, &NoNav),
            InputDecision::Execute(Action::SplitRight)
        );

        // macOS Option+Shift+d produces logical_key = "Î", key_without_modifiers = "d"
        let alt_shift_mods = ModifiersState::ALT | ModifiersState::SHIFT;
        let code_down = resolve_core_key_code(
            &Key::Character("Î".into()),
            &Key::Character("d".into()),
            PhysicalKey::Code(WinitKeyCode::KeyD),
            alt_shift_mods,
        )
        .unwrap();
        let ev_down = CoreKeyEvent {
            code: code_down,
            mods: Modifiers {
                ctrl: false,
                alt: true,
                shift: true,
                logo: false,
            },
            left_alt: true,
            unshifted: None,
            base_layout: None,
            kind: KeyEventKind::Press,
        };
        assert_eq!(
            router.route(&ev_down, &NoNav),
            InputDecision::Execute(Action::SplitDown)
        );
    }

    #[test]
    fn shift_symbol_preserves_logical_key_for_prefix_hints() {
        let code = resolve_core_key_code(
            &Key::Character("?".into()),
            &Key::Character("/".into()),
            PhysicalKey::Code(WinitKeyCode::Slash),
            ModifiersState::SHIFT,
        )
        .unwrap();
        assert_eq!(code, CoreKeyCode::Char('?'));
    }

    #[test]
    fn font_scoring_prefers_regular_mono_over_bold_italic_propo() {
        assert!(font_candidate_score("cicaregular") > font_candidate_score("cicabold"));
        assert!(font_candidate_score("cicaregular") > font_candidate_score("cicabolditalic"));
        assert!(
            font_candidate_score("firacodenerdfontmonoregular")
                > font_candidate_score("firacodenerdfontproporegular")
        );
        assert!(
            font_candidate_score("firacodenerdfontmonoregular")
                > font_candidate_score("firacodenerdfontmonolight")
        );
    }

    #[test]
    fn agent_scan_throttles_under_250ms_even_when_empty() {
        assert!(should_throttle_agent_scan(
            std::time::Duration::from_millis(0)
        ));
        assert!(should_throttle_agent_scan(
            std::time::Duration::from_millis(249)
        ));
        assert!(!should_throttle_agent_scan(
            std::time::Duration::from_millis(250)
        ));
    }

    #[test]
    fn deferred_agent_scan_deadline_schedules_when_deferred() {
        let last = std::time::Instant::now();
        assert_eq!(deferred_agent_scan_deadline(false, last), None);
        assert_eq!(
            deferred_agent_scan_deadline(true, last),
            Some(last + AGENT_SCAN_INTERVAL)
        );
    }

    #[test]
    fn coalesce_agent_notifications_combines_multiple_panes() {
        assert_eq!(coalesce_agent_notifications(&[]), None);

        let single = vec![(
            1,
            "Claude Code - Ask".to_string(),
            "ws1: Allow once?".to_string(),
        )];
        assert_eq!(
            coalesce_agent_notifications(&single),
            Some((
                Some(1),
                "Claude Code - Ask".to_string(),
                "ws1: Allow once?".to_string()
            ))
        );

        let multi = vec![
            (
                1,
                "Claude Code - Ask".to_string(),
                "ws1: Do you want to edit?".to_string(),
            ),
            (2, "Codex - Done".to_string(), "ws2: Completed".to_string()),
        ];
        let coalesced = coalesce_agent_notifications(&multi).unwrap();
        assert_eq!(coalesced.0, Some(1));
        assert!(coalesced.1.contains("2"));
        assert!(coalesced.2.contains("Claude Code - Ask"));
        assert!(coalesced.2.contains("Codex - Done"));
        assert!(coalesced.2.contains("ws1: Do you want to edit?"));
        assert!(coalesced.2.contains("ws2: Completed"));
    }

    #[test]
    fn notification_throttle_is_per_pane() {
        let t0 = std::time::Instant::now();
        let soon = t0 + std::time::Duration::from_millis(200);
        let later = t0 + std::time::Duration::from_secs(1);
        let mut last_by_pane: HashMap<Option<PaneId>, std::time::Instant> = HashMap::new();

        assert!(notification_due_for_pane(&last_by_pane, Some(1), t0));
        last_by_pane.insert(Some(1), t0);

        // 同じペインは 1 秒未満は抑止されるが、別ペインは即時に通知できる
        assert!(!notification_due_for_pane(&last_by_pane, Some(1), soon));
        assert!(notification_due_for_pane(&last_by_pane, Some(2), soon));
        assert!(notification_due_for_pane(&last_by_pane, Some(1), later));
    }

    #[test]
    fn light_presets_use_light_visuals() {
        for name in THEME_PRESETS {
            let (_, theme) = resolve_theme_preset(name).unwrap();
            let expect_light = matches!(
                *name,
                "Solarized Light" | "GitHub Light" | "Gruvbox Light" | "Tokyo Night Day"
            );
            assert_eq!(theme.is_light(), expect_light, "{name}");
        }
    }

    #[test]
    fn normalize_drawer_ratios_handles_valid_and_invalid_inputs() {
        let equal = normalize_drawer_ratios(3, &[]);
        assert_eq!(equal.len(), 3);
        assert!((equal.iter().sum::<f32>() - 1.0).abs() < 1e-5);

        let custom = normalize_drawer_ratios(2, &[3.0, 1.0]);
        assert!((custom[0] - 0.75).abs() < 1e-5);
        assert!((custom[1] - 0.25).abs() < 1e-5);

        let fallback = normalize_drawer_ratios(2, &[1.0, -0.5]);
        assert!((fallback[0] - 0.5).abs() < 1e-5);
        assert!((fallback[1] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn resolve_pane_plugin_idx_matches_configured_id_or_falls_back() {
        use term_core::config::DrawerPluginConfig;
        let plugins = vec![
            DrawerPluginConfig {
                id: "github".to_string(),
                ..Default::default()
            },
            DrawerPluginConfig {
                id: "docs".to_string(),
                ..Default::default()
            },
            DrawerPluginConfig {
                id: "calendar".to_string(),
                ..Default::default()
            },
        ];
        let configured = vec!["calendar".to_string(), "missing".to_string()];
        assert_eq!(resolve_pane_plugin_idx(0, &configured, &plugins), 2);
        assert_eq!(resolve_pane_plugin_idx(1, &configured, &plugins), 1);
        assert_eq!(resolve_pane_plugin_idx(2, &configured, &plugins), 2);
    }

    #[test]
    fn resolve_preview_target_returns_only_non_active_views() {
        let mut mgr = WorkspaceManager::new(1);
        mgr.add_tab(2);
        mgr.switch_tab(0);
        let dev_idx = mgr.add_workspace("Dev 1".to_string(), 3);
        mgr.add_tab(4);
        mgr.switch_tab(1);
        mgr.switch_workspace(0);

        // アクティブなワークスペース＆アクティブなタブにはプレビュー不要
        assert_eq!(resolve_preview_target(&mgr, None), None);
        assert_eq!(resolve_preview_target(&mgr, Some((0, None))), None);
        assert_eq!(resolve_preview_target(&mgr, Some((0, Some(0)))), None);

        // 同じワークスペースでも別タブをホバーしたときはプレビュー対象になる
        assert_eq!(
            resolve_preview_target(&mgr, Some((0, Some(1)))),
            Some((0, 1))
        );

        // 別ワークスペースにホバーしたときはそのワークスペースのアクティブタブになる
        assert_eq!(
            resolve_preview_target(&mgr, Some((dev_idx, None))),
            Some((dev_idx, 1))
        );
        assert_eq!(
            resolve_preview_target(&mgr, Some((dev_idx, Some(0)))),
            Some((dev_idx, 0))
        );

        // 範囲外は無視する
        assert_eq!(resolve_preview_target(&mgr, Some((99, None))), None);
        assert_eq!(
            resolve_preview_target(&mgr, Some((dev_idx, Some(99)))),
            None
        );
    }

    #[test]
    fn select_effective_preview_hover_prioritizes_hover_then_goto_then_left_drawer() {
        // マウスホバーが最優先
        assert_eq!(
            select_effective_preview_hover(
                Some((2, Some(1))),
                true,
                Some((1, Some(0))),
                Some((3, Some(0))),
                true,
                4,
            ),
            Some((2, Some(1)))
        );

        // GoTo モーダルが開いていればホバー -> 選択中の順に優先
        assert_eq!(
            select_effective_preview_hover(
                None,
                true,
                Some((1, Some(0))),
                Some((3, Some(0))),
                true,
                4
            ),
            Some((1, Some(0)))
        );
        assert_eq!(
            select_effective_preview_hover(None, true, None, Some((3, Some(0))), true, 4),
            Some((3, Some(0)))
        );

        // GoTo が閉じていて左ドロワー選択モード中なら left_selected を使う
        assert_eq!(
            select_effective_preview_hover(
                None,
                false,
                Some((1, Some(0))),
                Some((3, Some(0))),
                true,
                4
            ),
            Some((4, None))
        );

        // どれにも該当しなければ None
        assert_eq!(
            select_effective_preview_hover(None, false, None, Some((3, Some(0))), false, 4),
            None
        );
    }

    #[test]
    fn floating_terminal_rect_places_window_per_position() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));

        let center = floating_terminal_rect(screen, FloatingTerminalPosition::Center);
        assert_eq!(center.center(), screen.center());
        assert!(center.width() > 800.0 && center.height() > 500.0);

        let top = floating_terminal_rect(screen, FloatingTerminalPosition::Top);
        assert_eq!(top.min, Pos2::new(12.0, 12.0));
        assert!(top.width() > 1100.0 && top.height() < 400.0);

        let bottom = floating_terminal_rect(screen, FloatingTerminalPosition::Bottom);
        assert_eq!(bottom.min.x, 12.0);
        assert!((bottom.max.y - 788.0).abs() < 1e-3);
        assert!(bottom.width() > 1100.0 && bottom.height() < 400.0);

        let left = floating_terminal_rect(screen, FloatingTerminalPosition::Left);
        assert_eq!(left.min, Pos2::new(12.0, 12.0));
        assert!((left.height() - 776.0).abs() < 1e-3);
        assert!(left.width() < 600.0);

        let right = floating_terminal_rect(screen, FloatingTerminalPosition::Right);
        assert!((right.max.x - 1188.0).abs() < 1e-3);
        assert_eq!(right.min.y, 12.0);
        assert!((right.height() - 776.0).abs() < 1e-3);
    }

    #[test]
    fn key_to_core_code_maps_backquote_character() {
        let code = key_to_core_code(&Key::Character("`".into()), ModifiersState::CONTROL);
        assert_eq!(code, Some(CoreKeyCode::Backquote));
    }

    #[test]
    fn parse_global_hotkey_handles_empty_global_prefix_and_mods() {
        assert_eq!(parse_global_hotkey(""), None);
        assert_eq!(parse_global_hotkey("   "), None);
        assert_eq!(
            parse_global_hotkey("ctrl+alt+space"),
            Some(HotKey::new(
                Some(HotKeyModifiers::CONTROL | HotKeyModifiers::ALT),
                HotKeyCode::Space
            ))
        );
        assert_eq!(
            parse_global_hotkey("global:cmd+shift+`"),
            Some(HotKey::new(
                Some(HotKeyModifiers::META | HotKeyModifiers::SHIFT),
                HotKeyCode::Backquote
            ))
        );
    }

    #[test]
    fn quick_terminal_window_bounds_places_window_per_position() {
        let (x, y, w, h) =
            quick_terminal_window_bounds(0.0, 0.0, 1440.0, 900.0, FloatingTerminalPosition::Top);
        assert!(y < 100.0 && x > 200.0 && w > h);

        let (x, y, w, h) =
            quick_terminal_window_bounds(0.0, 0.0, 1440.0, 900.0, FloatingTerminalPosition::Bottom);
        assert!(y + h > 850.0 && x > 200.0 && w > h);

        let (x, y, w, h) =
            quick_terminal_window_bounds(0.0, 0.0, 1440.0, 900.0, FloatingTerminalPosition::Center);
        assert!((x + w * 0.5 - 720.0).abs() < 1e-6);
        assert!((y + h * 0.5 - 450.0).abs() < 1e-6);

        let (x, y, w, h) =
            quick_terminal_window_bounds(0.0, 0.0, 1440.0, 900.0, FloatingTerminalPosition::Left);
        assert_eq!(x, 20.0);
        assert!(h > w && (y + h * 0.5 - 450.0).abs() < 1e-6);

        let (x, y, w, h) =
            quick_terminal_window_bounds(0.0, 0.0, 1440.0, 900.0, FloatingTerminalPosition::Right);
        assert!((x + w - 1420.0).abs() < 1e-6);
        assert!(h > w && (y + h * 0.5 - 450.0).abs() < 1e-6);
    }

    #[test]
    fn parse_calendar_time_range_extracts_ranges_and_skips_all_day() {
        assert_eq!(
            parse_calendar_time_range("10:00 - 11:30 · Work · Zoom"),
            Some((600, 690))
        );
        assert_eq!(
            parse_calendar_time_range("09:00 · Standup"),
            Some((540, 570))
        );
        assert_eq!(
            parse_calendar_time_range("23:30 - 00:30 · Late"),
            Some((1410, 1440))
        );
        assert_eq!(parse_calendar_time_range("All day · Holiday"), None);
        assert_eq!(parse_calendar_time_range(""), None);
    }

    #[test]
    fn terminal_area_respects_titlebar_tabs_and_drawers() {
        let r = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Always,
            true,
            false,
            true,
            2,
            true,
            true,
        );
        // macOS (titlebar_tabs = true): タブはタイトルバーに統合されるので上端はバー 1 本分
        assert_eq!(r.x, LEFT_DRAWER_WIDTH);
        assert_eq!(r.y, MACOS_TITLEBAR_HEIGHT);
        assert_eq!(r.width, 1280.0 - LEFT_DRAWER_WIDTH - RIGHT_DRAWER_WIDTH);
        assert_eq!(r.height, 720.0 - MACOS_TITLEBAR_HEIGHT);

        // macOS (titlebar_tabs = false): タイトルバー + 別段タブバー
        let mac_separate_tabs = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Hidden,
            false,
            false,
            false,
            2,
            true,
            false,
        );
        assert_eq!(mac_separate_tabs.y, MACOS_TITLEBAR_HEIGHT + TAB_BAR_HEIGHT);

        let mac_single = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Hidden,
            false,
            false,
            true,
            1,
            true,
            true,
        );
        assert_eq!(mac_single.y, MACOS_TITLEBAR_HEIGHT);

        // macOS 以外 / フルスクリーン: タブが複数のときだけタブバー分下げる
        let other_tabs = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Hidden,
            false,
            false,
            true,
            2,
            false,
            true,
        );
        assert_eq!(other_tabs.y, TAB_BAR_HEIGHT);
        assert_eq!(other_tabs.width, 1280.0 - RIGHT_RAIL_WIDTH);

        let other_single = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Hidden,
            false,
            false,
            true,
            1,
            false,
            true,
        );
        assert_eq!(other_single.y, 0.0);

        let full = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Hidden,
            false,
            false,
            false,
            1,
            false,
            true,
        );
        assert_eq!(full.x, 0.0);
        assert_eq!(full.y, 0.0);
        assert_eq!(full.width, 1280.0);
        assert_eq!(full.height, 720.0);

        let tiny = compute_terminal_area(
            120.0,
            90.0,
            LeftDrawerMode::Always,
            true,
            true,
            true,
            3,
            true,
            true,
        );
        assert!(tiny.width >= 100.0);
        assert!(tiny.height >= 80.0);
    }

    #[test]
    fn go_to_lists_and_jumps_to_hidden_pane_while_zoomed() {
        let mut manager = WorkspaceManager::new(1);
        let p1 = 1;
        let p2 = 2;
        manager
            .active_tab_mut()
            .split_focused(p2, SplitDirection::Horizontal);
        manager.active_tab_mut().toggle_zoom();
        assert!(manager.active_tab().zoomed);
        assert_eq!(manager.active_tab().focused_pane, p2);

        let area = CoreRect {
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 800.0,
        };
        let visible_before = manager.active_tab().visible_rects(area);
        assert_eq!(visible_before.len(), 1);
        assert_eq!(visible_before[0].0, p2);
        assert_eq!(visible_before[0].1.width, area.width);

        // ズーム中でも go_to は全ペインを列挙し、隠れている p1 へ移動できる
        let items = filtered_go_to_items(&manager, "");
        let target = items
            .iter()
            .find(|item| item.pane_id == p1)
            .expect("hidden pane p1 should be listed in go_to while zoomed");
        manager.switch_workspace(target.ws_idx);
        manager.switch_tab(target.tab_idx);
        manager.active_tab_mut().focused_pane = target.pane_id;

        assert!(manager.active_tab().zoomed);
        assert_eq!(manager.active_tab().focused_pane, p1);
        let visible_after = manager.active_tab().visible_rects(area);
        assert_eq!(visible_after.len(), 1);
        assert_eq!(visible_after[0].0, p1);
        assert_eq!(visible_after[0].1.width, area.width);
    }

    #[test]
    fn go_to_and_palette_use_workspace_local_pane_numbers() {
        let mut manager = WorkspaceManager::new(1);
        let ws_b = manager.add_workspace("Dev".to_string(), 100);
        manager
            .active_tab_mut()
            .split_focused(150, SplitDirection::Horizontal);
        manager.rename_pane(150, "Logs".to_string());

        let items = filtered_go_to_items(&manager, "pane 2");
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].ws_idx, items[0].pane_id, items[0].pane_number),
            (ws_b, 150, 2)
        );
        // 内部 PaneId では検索にヒットしない
        assert!(filtered_go_to_items(&manager, "pane 100").is_empty());
        let master = filtered_go_to_items(&manager, "master space");
        assert_eq!(master.len(), 1);
        assert_eq!(master[0].pane_number, 1);

        let labels: Vec<String> = palette_items(&manager)
            .into_iter()
            .map(|it| it.label)
            .collect();
        assert!(labels.contains(&"Pane: Dev / Tab 1 / Pane 1".to_string()));
        assert!(labels.contains(&"Pane: Dev / Tab 1 / Logs (Pane 2)".to_string()));
        assert!(!labels.iter().any(|l| l.contains("Pane 100")));
    }

    #[test]
    fn initial_go_to_selected_idx_points_at_focused_pane() {
        let mut manager = WorkspaceManager::new(1);
        let ws_b = manager.add_workspace("Dev".to_string(), 100);
        manager
            .active_tab_mut()
            .split_focused(150, SplitDirection::Horizontal);
        manager.active_tab_mut().focused_pane = 150;

        let items = filtered_go_to_items(&manager, "");
        let idx = initial_go_to_selected_idx(&items);
        assert!(idx > 0, "focused pane lives in the 2nd workspace");
        assert_eq!((items[idx].ws_idx, items[idx].pane_id), (ws_b, 150));
        assert!(items[idx].is_focused);

        let mut unfocused = items.clone();
        unfocused.iter_mut().for_each(|it| it.is_focused = false);
        assert_eq!(initial_go_to_selected_idx(&unfocused), 0);
        assert_eq!(initial_go_to_selected_idx(&[]), 0);
    }

    #[test]
    fn opaque_modal_bg_ignores_background_opacity() {
        for bg in [[0x1a, 0x1b, 0x26], [0xf5, 0xf5, 0xf5]] {
            assert!(panel_color(bg, 0.5).a() < 255);
            let c = opaque_modal_bg(bg);
            assert_eq!(c.a(), 255);
            assert_eq!((c.r(), c.g(), c.b()), (bg[0], bg[1], bg[2]));
        }
    }

    #[test]
    fn session_names_roundtrip_and_left_drawer_collapsed_area() {
        let dir = std::env::temp_dir().join(format!("conductty-sess-test-{}", std::process::id()));
        let path = dir.join("session.json");
        let names = vec!["Master Space".to_string(), "Dev 1".to_string()];
        save_session_names(&path, &names);
        let raw = std::fs::read_to_string(&path).expect("read saved session");
        let parsed: Vec<String> = serde_json::from_str(&raw).expect("parse saved session");
        assert_eq!(parsed, names);
        let _ = std::fs::remove_dir_all(&dir);

        let collapsed = compute_terminal_area(
            1280.0,
            720.0,
            LeftDrawerMode::Collapsed,
            false,
            false,
            false,
            1,
            true,
            true,
        );
        assert_eq!(collapsed.x, LEFT_RAIL_WIDTH);
        assert_eq!(collapsed.width, 1280.0 - LEFT_RAIL_WIDTH);
    }

    #[test]
    fn find_pane_location_resolves_workspace_and_tab_for_notification_click() {
        let mut manager = WorkspaceManager::new(1);
        manager
            .active_tab_mut()
            .split_focused(2, SplitDirection::Horizontal);
        manager.add_tab(3);
        manager.add_workspace("Dev 1".to_string(), 4);

        assert_eq!(find_pane_location(&manager, 1), Some((0, 0)));
        assert_eq!(find_pane_location(&manager, 2), Some((0, 0)));
        assert_eq!(find_pane_location(&manager, 3), Some((0, 1)));
        assert_eq!(find_pane_location(&manager, 4), Some((1, 0)));
        assert_eq!(find_pane_location(&manager, 999), None);
    }

    #[test]
    fn link_modifier_and_open_target_branching() {
        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;
        let cmd_shift = ModifiersState::SUPER | ModifiersState::SHIFT;
        let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;

        assert!(is_link_modifier_held(true, cmd));
        assert!(is_link_modifier_held(true, cmd_shift));
        assert!(!is_link_modifier_held(true, ctrl));

        assert!(is_link_modifier_held(false, ctrl));
        assert!(is_link_modifier_held(false, ctrl_shift));
        assert!(!is_link_modifier_held(false, cmd));

        // Shift なし + embedded_browser 有効 + 対応 OS => 設定値 (Floating / Drawer / External) に従う
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::Floating, false, true, true),
            LinkOpenTarget::FloatingBrowser
        );
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::Drawer, false, true, true),
            LinkOpenTarget::RightDrawer
        );
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::External, false, true, true),
            LinkOpenTarget::ExternalBrowser
        );
        // Shift あり => 設定に関わらず外部ブラウザ
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::Floating, true, true, true),
            LinkOpenTarget::ExternalBrowser
        );
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::Drawer, true, true, true),
            LinkOpenTarget::ExternalBrowser
        );
        // embedded_browser 無効 => 外部ブラウザへフォールバック
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::Floating, false, false, true),
            LinkOpenTarget::ExternalBrowser
        );
        // 内蔵ブラウザ非対応 OS（Linux 等）=> 外部ブラウザへフォールバック
        assert_eq!(
            decide_link_open_target(UrlOpenTarget::Floating, false, true, false),
            LinkOpenTarget::ExternalBrowser
        );
    }

    #[test]
    fn click_through_guard_blocks_only_inside_floating_browser_or_modal() {
        // 通常状態（全画面 CentralPanel で egui が consumed を返しても）クリック・選択・リンクを通す
        assert!(!should_block_terminal_mouse(false, false, false));
        assert!(should_block_terminal_mouse(true, false, false));
        assert!(should_block_terminal_mouse(false, true, false));
        assert!(should_block_terminal_mouse(true, true, false));
        // ドラッグ選択中のリリースは終端処理を許可
        assert!(!should_block_terminal_mouse(false, false, true));
        assert!(!should_block_terminal_mouse(true, false, true));
        assert!(!should_block_terminal_mouse(false, true, true));
        assert!(!should_block_terminal_mouse(true, true, true));

        let rect = CoreRect {
            x: 100.0,
            y: 80.0,
            width: 500.0,
            height: 400.0,
        };
        assert!(rect_contains_pos(rect, Pos2::new(100.0, 80.0)));
        assert!(rect_contains_pos(rect, Pos2::new(350.0, 200.0)));
        assert!(!rect_contains_pos(rect, Pos2::new(99.0, 200.0)));
        assert!(!rect_contains_pos(rect, Pos2::new(350.0, 481.0)));
    }

    #[test]
    fn floating_browser_bounds_places_frame_and_webview_below_toolbar() {
        let win = (1440.0, 900.0);
        let toolbar_h = 38.0;
        for pos in [
            FloatingTerminalPosition::Center,
            FloatingTerminalPosition::Top,
            FloatingTerminalPosition::Bottom,
            FloatingTerminalPosition::Left,
            FloatingTerminalPosition::Right,
        ] {
            let (frame, webview) = floating_browser_bounds(win, pos, toolbar_h);
            assert!(frame.x >= 0.0 && frame.y >= 0.0);
            assert!(frame.x + frame.width <= win.0 + 0.1);
            assert!(frame.y + frame.height <= win.1 + 0.1);
            assert!((webview.x - frame.x as f64).abs() < 0.01);
            assert!((webview.y - (frame.y + toolbar_h) as f64).abs() < 0.01);
            assert!((webview.width - frame.width as f64).abs() < 0.01);
            assert!((webview.height - (frame.height - toolbar_h) as f64).abs() < 0.01);
        }

        let (left_frame, _) =
            floating_browser_bounds(win, FloatingTerminalPosition::Left, toolbar_h);
        let (right_frame, _) =
            floating_browser_bounds(win, FloatingTerminalPosition::Right, toolbar_h);
        assert!(left_frame.x < right_frame.x);

        let (top_frame, _) = floating_browser_bounds(win, FloatingTerminalPosition::Top, toolbar_h);
        let (bottom_frame, _) =
            floating_browser_bounds(win, FloatingTerminalPosition::Bottom, toolbar_h);
        assert!(top_frame.y < bottom_frame.y);
    }

    #[test]
    fn palette_items_includes_toggle_floating_browser() {
        let mgr = WorkspaceManager::new(1);
        let items = palette_items(&mgr);
        assert!(items.iter().any(|it| {
            it.label == "Toggle Floating Browser"
                && it.command == PaletteCommand::Run(Action::ToggleFloatingBrowser)
        }));
    }

    #[test]
    fn double_alt_triggers_floating_browser_and_cancels_on_other_keys() {
        let mut ctrl_det = DoubleTapDetector::default();
        let mut alt_det = DoubleTapDetector::default();
        let alt_key = Key::Named(NamedKey::Alt);
        let ctrl_key = Key::Named(NamedKey::Control);
        let d_key = Key::Character("d".into());
        let t0 = std::time::Instant::now();

        // 1回目 Alt 単独タップ
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Pressed,
                false,
                ModifiersState::ALT,
                t0,
            ),
            DoubleTapOutcome::Consumed
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Released,
                false,
                ModifiersState::empty(),
                t0 + std::time::Duration::from_millis(50),
            ),
            DoubleTapOutcome::Consumed
        );

        // 400ms 以内の 2回目 Alt 単独タップで ToggleFloatingBrowser が発火
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Pressed,
                false,
                ModifiersState::ALT,
                t0 + std::time::Duration::from_millis(150),
            ),
            DoubleTapOutcome::Consumed
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Released,
                false,
                ModifiersState::empty(),
                t0 + std::time::Duration::from_millis(200),
            ),
            DoubleTapOutcome::Trigger(Action::ToggleFloatingBrowser)
        );

        // Alt+d が挟まった場合はダブルタップがキャンセルされる
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Pressed,
                false,
                ModifiersState::ALT,
                t0 + std::time::Duration::from_millis(300),
            ),
            DoubleTapOutcome::Consumed
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &d_key,
                ElementState::Pressed,
                false,
                ModifiersState::ALT,
                t0 + std::time::Duration::from_millis(320),
            ),
            DoubleTapOutcome::PassThrough
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Released,
                false,
                ModifiersState::empty(),
                t0 + std::time::Duration::from_millis(340),
            ),
            DoubleTapOutcome::Consumed
        );
        // 直後に Alt 単独タップをもう 1 回しても 2 回目扱いにならず発火しない
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Pressed,
                false,
                ModifiersState::ALT,
                t0 + std::time::Duration::from_millis(380),
            ),
            DoubleTapOutcome::Consumed
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Released,
                false,
                ModifiersState::empty(),
                t0 + std::time::Duration::from_millis(400),
            ),
            DoubleTapOutcome::Consumed
        );

        // Alt 1回目タップの後に Ctrl が挟まった場合もリセットされる
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &ctrl_key,
                ElementState::Pressed,
                false,
                ModifiersState::CONTROL,
                t0 + std::time::Duration::from_millis(420),
            ),
            DoubleTapOutcome::Consumed
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Pressed,
                false,
                ModifiersState::ALT,
                t0 + std::time::Duration::from_millis(450),
            ),
            DoubleTapOutcome::Consumed
        );
        assert_eq!(
            process_double_tap_key(
                true,
                true,
                &mut ctrl_det,
                &mut alt_det,
                &alt_key,
                ElementState::Released,
                false,
                ModifiersState::empty(),
                t0 + std::time::Duration::from_millis(470),
            ),
            DoubleTapOutcome::Consumed
        );
    }

    #[test]
    fn parse_no_focus_flag_matches_truthy_values_only() {
        assert!(parse_no_focus_flag(Some("1")));
        assert!(parse_no_focus_flag(Some("true")));
        assert!(parse_no_focus_flag(Some(" TRUE ")));
        assert!(!parse_no_focus_flag(None));
        assert!(!parse_no_focus_flag(Some("")));
        assert!(!parse_no_focus_flag(Some("0")));
        assert!(!parse_no_focus_flag(Some("false")));
    }
}
