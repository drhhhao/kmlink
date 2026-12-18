export type Side = "left" | "right" | "top" | "bottom";
export type PageId = "space" | "share" | "conn" | "general" | "logs";
export type PlatformKind = "windows" | "macos";

export interface MonitorInfo {
  l: number;
  t: number;
  r: number;
  b: number;
  dpi: number | null;
  primary: boolean;
  key?: string;
  hidden?: boolean;
  /** 系统屏幕朝向（0 / 90 / 180 / 270 度） */
  orientation?: number;
}

export interface PendingRotationInfo {
  node_id: string;
  node_num: number;
  node_name: string;
  role_label: string;
  orientation: number;
  prev_orientation: number;
  expires_at_ms: number;
  total_ms: number;
}

export interface LayoutState {
  side: Side;
  offset: number;
  scale: number;
}

export interface NodePos {
  x: number;
  y: number;
  scale: number;
}

export interface CanvasSnapshot {
  rev: number;
  local_pos: NodePos;
}

export type PeerSource = "configured" | "discovered" | "inbound";

export interface PeerSnapshot {
  id: string;
  num: number;
  name: string;
  config_addr: string;
  addr: string;
  connected: boolean;
  via_usb: boolean;
  source: PeerSource;
  app_version: string;
  caps: number;
  supports_multi: boolean;
  supports_upd: boolean;
  supports_monitor_shield?: boolean;
  supports_rotate?: boolean;
  supports_calibrate?: boolean;
  monitors: MonitorInfo[];
  hidden_monitors?: MonitorInfo[];
  monitors_known: boolean;
  pos: NodePos;
  driving: boolean;
  driven_by: boolean;
  kbd_out: boolean;
  paused?: boolean;
  last_error: string;
}

export interface DisconnectedPeer {
  id: string;
  name: string;
  addr: string;
  source: PeerSource | string;
}

export interface UpdateInfo {
  /** "" | "checking" | "latest" | "avail" | "down" | "restart" | "fail" | "done" */
  state: string;
  version: string;
  pct: number;
  error: string;
}

export interface LogEntry {
  id: number;
  timestamp: string;
  message: string;
}

export interface FileProgressInfo {
  label: string;
  done_bytes: number;
  total_bytes: number;
}

export interface PendingFileOfferInfo {
  label: string;
  bytes: number;
}

export interface HotkeyOption {
  code: number;
  label: string;
}

export interface AppSnapshot {
  daemon_running: boolean;
  app_version: string;

  connected: boolean;
  paused: boolean;
  via_usb: boolean;
  peer_name: string;
  peer_addr: string;
  peer_app: string;
  peer_upd: boolean;
  last_error: string;
  kbd_out: boolean;

  local_name: string;
  local_ips: string[];
  port: number;
  me_one: boolean;
  local_num: number;
  peer_num: number;

  peer_config: string;
  key: string;

  local_monitors: MonitorInfo[];
  local_hidden_monitors?: MonitorInfo[];
  peer_monitors: MonitorInfo[];
  peer_known: boolean;
  layout: LayoutState;

  share_mouse: boolean;
  share_keyboard: boolean;
  mouse_speed: number;
  kbd_follow: boolean;

  audio_enabled: boolean;
  audio_slot: number;
  audio_last_slot: number;
  audio_hint: string;
  audio_volume: number;

  clip_enabled: boolean;
  clip_files: boolean;
  clip_notify: boolean;
  clip_images: boolean;

  autostart: boolean;
  hotkey_vk: number;
  hotkey_label: string;

  update: UpdateInfo;

  // ── 跨平台扩展能力（可选；Windows 后端省略时保持原有默认行为） ──
  platform?: PlatformKind;
  accessibility_granted?: boolean;
  invert_wheel?: boolean;
  smart_modifiers?: boolean;
  max_file_auto_fetch_mb?: number;
  hotkey_options?: HotkeyOption[];
  supports_autostart?: boolean;
  supports_updater?: boolean;
  supports_clip_notify?: boolean;
  supports_clip_images?: boolean;
  supports_port_edit?: boolean;
  supports_logs_tab?: boolean;
  file_progress?: FileProgressInfo | null;
  pending_file_offer?: PendingFileOfferInfo | null;
  logs?: LogEntry[];

  // ── 多机互联扩展字段（可选；旧版 2-PC 后端省略时自动回落单对等方视图） ──
  local_id?: string;
  connected_count?: number;
  supports_multi?: boolean;
  canvas?: CanvasSnapshot;
  peers?: PeerSnapshot[];
  disconnected_peers?: DisconnectedPeer[];
  audio_target?: string;
  audio_last_target?: string;
  supports_local_rotate?: boolean;
  pending_rotation?: PendingRotationInfo | null;
}

export type UiCmd =
  | { cmd: "get_snapshot" }
  | { cmd: "set_pause"; paused: boolean }
  | { cmd: "set_peer_pause"; id: string; paused: boolean }
  | { cmd: "set_share"; mouse?: boolean; keyboard?: boolean }
  | { cmd: "set_mouse_speed"; speed: number }
  | { cmd: "set_kbd_follow"; enabled: boolean }
  | { cmd: "set_invert_wheel"; enabled: boolean }
  | { cmd: "set_smart_modifiers"; enabled: boolean }
  | { cmd: "set_audio_slot"; slot: number }
  | { cmd: "set_audio_target"; target: string }
  | { cmd: "set_audio_toggle"; enabled: boolean }
  | { cmd: "set_audio_volume"; volume: number }
  | { cmd: "set_clipboard"; enabled?: boolean; files?: boolean; notify?: boolean; images?: boolean }
  | { cmd: "set_layout"; side: Side; offset: number; scale: number }
  | { cmd: "set_canvas"; nodes: Record<string, NodePos> }
  | { cmd: "set_canvas_node"; id: string; x: number; y: number; scale: number }
  | { cmd: "set_local_name"; name: string }
  | { cmd: "rename_peer"; name: string }
  | { cmd: "rename_peer_by_id"; id: string; name: string }
  | { cmd: "set_peer_addr"; peer: string }
  | { cmd: "add_peer"; addr: string }
  | { cmd: "remove_peer"; id: string; addr?: string }
  | { cmd: "reconnect_peer"; id: string; addr?: string }
  | { cmd: "forget_disconnected_peer"; id: string; addr?: string }
  | { cmd: "set_monitor_hidden"; node_id: string; key: string; hidden: boolean }
  | { cmd: "restore_all_monitors" }
  | { cmd: "set_monitor_orientation"; node_id: string; key: string; orientation: number }
  | { cmd: "confirm_monitor_orientation"; node_id: string; keep: boolean }
  | { cmd: "start_calibration"; peer_id: string; axis?: "horizontal" | "vertical"; dual?: boolean }
  | { cmd: "start_local_calibration"; node_id: string; axis?: "horizontal" | "vertical" }
  | { cmd: "cancel_calibration" }
  | { cmd: "set_port"; port: number }
  | { cmd: "set_key"; key: string }
  | { cmd: "rotate_key" }
  | { cmd: "set_autostart"; enabled: boolean }
  | { cmd: "set_hotkey"; vk: number }
  | { cmd: "set_max_file_auto_fetch_mb"; mb: number }
  | { cmd: "request_accessibility" }
  | { cmd: "fetch_pending_files" }
  | { cmd: "cancel_file_fetch" }
  | { cmd: "check_update" }
  | { cmd: "start_update" }
  | { cmd: "open_settings" }
  | { cmd: "open_config_dir" }
  | { cmd: "quit" };

export interface CmdReply {
  ok: boolean;
  error?: string;
  snapshot?: AppSnapshot;
}

export interface InitialMeta {
  dark: boolean;
  theme_locked: boolean;
  initial_page: string | null;
  daemon_mode: boolean;
  platform?: PlatformKind;
}
