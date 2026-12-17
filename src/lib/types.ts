// Bentuk data yang dipakai bersama frontend & mirror dari struct Rust.
// Jaga tetap sinkron dengan src-tauri/src/session/mod.rs.

export type SessionId = number;

/** Potongan output byte dari sebuah sesi, byte di-encode base64. */
export interface SessionOutput {
  session_id: number;
  data_b64: string;
  detected_vendor?: DeviceVendor;
}

export type Protocol = "ssh" | "telnet" | "serial" | "ftp" | "local";

/** Satu tab sesi di UI. `open` memulai koneksi & mengembalikan session_id backend. */
export interface Tab {
  /** id unik tab di frontend (bukan session_id backend). */
  key: number;
  title: string;
  protocol: Protocol;
  open: (onOutput: (bytes: Uint8Array, detectedVendor?: DeviceVendor) => void) => Promise<number>;
}

export type DeviceVendor =
  | "auto"
  | "cisco_ios"
  | "cisco_ios_router"
  | "cisco_ios_switch"
  | "cisco_nxos"
  | "mikrotik"
  | "huawei_vrp"
  | "juniper_junos"
  | "linux"
  | "generic";

export interface Profile {
  id: string;
  name: string;
  group_path: string;
  protocol: Protocol;
  host: string;
  port: number;
  username: string;
  auth_method: "password" | "key";
  key_path: string;
  has_password: boolean;
  /** Menandakan apakah profil memiliki Cisco Enable Password di keyring (D-36) */
  has_enable_password?: boolean;
  // Serial fields
  serial_port: string;
  baud_rate: number;
  data_bits: number;
  parity: string;
  stop_bits: number;
  // FTP fields
  ftps: boolean;
  /** Opt-in eksplisit: lewati verifikasi sertifikat FTPS (D-26, rentan MITM). */
  ftps_insecure?: boolean;
  // Misc
  legacy_mode: boolean;
  device_vendor?: DeviceVendor;
  /** Rekam output sesi ke file log di app_data_dir/logs/ */
  enable_logging?: boolean;
  /** ID perangkat di Network Config Manager bila ditautkan (D-39). */
  ncm_device_id?: string | null;
  /** Apakah profil diaktifkan untuk Click-to-Sync NCM (D-39). */
  ncm_sync_enabled?: boolean;
  /** Timestamp epoch ms sinkronisasi NCM terakhir. */
  ncm_last_sync_at?: number | null;
  /** Status sinkronisasi NCM terakhir ("ok" atau "error: ..."). */
  ncm_last_status?: string | null;
  created_at: number;
  updated_at: number;
}

export type NcmPayloadKind = "config" | "status" | "neighbors" | "mac" | "arp";

export interface NcmConfig {
  url: string;
  has_token: boolean;
  strict_mode: boolean;
}

export interface NcmDeviceSummary {
  id: string;
  label: string;
  vendor: string;
  devtype: string;
  status: string;
  site: string;
  mgmt: string;
  mgmt_all: string;
  ips: string[];
  lastConfigAt: string | null;
  neighborsFetchedAt: string | null;
  macFetchedAt: string | null;
  arpFetchedAt: string | null;
}

export interface NcmDevicesSummaryResponse {
  success: boolean;
  version: number;
  count: number;
  devices: NcmDeviceSummary[];
}

export interface NcmAutoMatchItem {
  profile_id: string;
  profile_name: string;
  group_path: string;
  host: string;
  protocol: string;
  status: "matched" | "ambiguous" | "unmatched" | "unsupported";
  current_device_id: string | null;
  current_sync_enabled: boolean;
  matched_device_id: string | null;
  matched_device_label: string | null;
  matched_device_vendor: string | null;
  matched_device_site: string | null;
  candidate_count: number;
}

export interface NcmIngestResponse {
  success: boolean;
  deviceId: string;
  deviceLabel: string;
  vendor: string;
  deviceVersion: number;
  syncedAt: string;
  configChanged: boolean;
  redactedSecrets: { type: string; count: number }[];
  applied: Record<string, Record<string, unknown>>;
  warnings: string[];
}

export interface NcmSyncResult {
  profile_id: string;
  profile_name: string;
  device_id: string;
  ok: boolean;
  aborted: boolean;
  error: string | null;
  failed_kind: string | null;
  error_snippet: string | null;
  response: NcmIngestResponse | null;
  warnings: string[];
}

export type SyncProgressEvent =
  | { stage: "connecting"; profile_id: string; profile_name: string; device_id: string }
  | { stage: "enabling"; profile_id: string }
  | { stage: "running_command"; profile_id: string; kind: string; command: string; index: number; total: number }
  | { stage: "command_ok"; profile_id: string; kind: string; command: string; bytes: number; duration_ms: number }
  | { stage: "command_warning"; profile_id: string; kind: string; command: string; message: string; snippet: string }
  | { stage: "command_error"; profile_id: string; kind: string; command: string; message: string; snippet: string }
  | { stage: "uploading"; profile_id: string; device_id: string }
  | { stage: "done"; profile_id: string; result: NcmSyncResult }
  | { stage: "aborted"; profile_id: string; reason: string };

export interface FileEntry {
  name: string;
  is_dir: boolean;
  size: number;
}

/** Satu snippet/macro command tersimpan di library. */
export interface Snippet {
  id: string;
  name: string;
  content: string;
  vendor?: string;        // opsional: filter per vendor
  category?: string;      // opsional: kategori bebas
  created_at: number;
}
