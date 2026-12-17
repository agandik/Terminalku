//! Engine Click-to-Sync Read-Only ke Network Config Manager (NCM) (Fase 19, D-37..D-40).
//!
//! Prinsip utama:
//! 1. Kredensial perangkat (SSH/Telnet/Enable) dan API Token NCM (`nad_...`) tetap
//!    terisolasi di OS Keyring dengan pembersihan memori `Zeroizing<String>`.
//! 2. Whitelist statis read-only mencegah pengiriman perintah konfigurasi/destruktif.
//! 3. Fail-Fast Strict Mode (default ON): error CLI, paging `--More--`, atau timeout pada
//!    satu command langsung menghentikan eksekusi sebelum command berikutnya dan membatalkan
//!    pengiriman payload ke NCM.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use russh::{ChannelMsg, Disconnect};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::profile::Profile;
use crate::session::is_cli_prompt_with_suffix;
use crate::session::ssh::{open_headless_channel, ClientHandler, SshAuth, SshParams};
use crate::session::ssh_compat::legacy_key_algorithms;
use crate::session::telnet::{escape_iac, IacParser, DO, IAC, OPT_ECHO, OPT_NAWS, OPT_SGA, WILL};

const MAX_RESPONSE_BUF_BYTES: usize = 6 * 1024 * 1024;
const PREFLIGHT_TIMEOUT_SECS: u64 = 20;

// ─── Tipe Konfigurasi, Kontrak API, & Progress Event ───────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NcmConfig {
    pub url: String,
    pub has_token: bool,
    pub strict_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NcmDeviceSummary {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub devtype: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub mgmt: String,
    #[serde(default)]
    pub mgmt_all: String,
    #[serde(default)]
    pub ips: Vec<String>,
    #[serde(default, rename = "lastConfigAt")]
    pub last_config_at: Option<String>,
    #[serde(default, rename = "neighborsFetchedAt")]
    pub neighbors_fetched_at: Option<String>,
    #[serde(default, rename = "macFetchedAt")]
    pub mac_fetched_at: Option<String>,
    #[serde(default, rename = "arpFetchedAt")]
    pub arp_fetched_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NcmDevicesSummaryResponse {
    pub success: bool,
    #[serde(default)]
    pub version: i64,
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub devices: Vec<NcmDeviceSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NcmAutoMatchItem {
    pub profile_id: String,
    pub profile_name: String,
    pub group_path: String,
    pub host: String,
    pub protocol: String,
    /// `"matched" | "ambiguous" | "unmatched" | "unsupported"`
    pub status: String,
    pub current_device_id: Option<String>,
    pub current_sync_enabled: bool,
    pub matched_device_id: Option<String>,
    pub matched_device_label: Option<String>,
    pub matched_device_vendor: Option<String>,
    pub matched_device_site: Option<String>,
    pub candidate_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NcmIngestMeta {
    pub host: String,
    pub protocol: String,
    pub profile_name: String,
    pub commands_run: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NcmIngestRequest {
    pub source: String,
    pub vendor: String,
    pub strict: bool,
    pub collected_at: String,
    pub payloads: BTreeMap<String, String>,
    pub meta: NcmIngestMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedSecretCount {
    #[serde(rename = "type")]
    pub secret_type: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NcmIngestResponse {
    pub success: bool,
    pub device_id: String,
    #[serde(default)]
    pub device_label: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub device_version: i64,
    #[serde(default)]
    pub synced_at: String,
    #[serde(default)]
    pub config_changed: bool,
    #[serde(default)]
    pub redacted_secrets: Vec<RedactedSecretCount>,
    #[serde(default)]
    pub applied: serde_json::Value,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct NcmServerErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    field: Option<String>,
    #[serde(default)]
    snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NcmSyncResult {
    pub profile_id: String,
    pub profile_name: String,
    pub device_id: String,
    pub ok: bool,
    pub aborted: bool,
    pub error: Option<String>,
    pub failed_kind: Option<String>,
    pub error_snippet: Option<String>,
    pub response: Option<NcmIngestResponse>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum SyncProgressEvent {
    Connecting {
        profile_id: String,
        profile_name: String,
        device_id: String,
    },
    Enabling {
        profile_id: String,
    },
    RunningCommand {
        profile_id: String,
        kind: String,
        command: String,
        index: usize,
        total: usize,
    },
    CommandOk {
        profile_id: String,
        kind: String,
        command: String,
        bytes: usize,
        duration_ms: u64,
    },
    CommandWarning {
        profile_id: String,
        kind: String,
        command: String,
        message: String,
        snippet: String,
    },
    CommandError {
        profile_id: String,
        kind: String,
        command: String,
        message: String,
        snippet: String,
    },
    Uploading {
        profile_id: String,
        device_id: String,
    },
    Done {
        profile_id: String,
        result: NcmSyncResult,
    },
    Aborted {
        profile_id: String,
        reason: String,
    },
}

/// State Tauri untuk pembatalan sinkronisasi yang sedang berjalan.
#[derive(Default)]
pub struct NcmSyncState {
    active: Mutex<Option<CancellationToken>>,
}

pub struct SyncCancelGuard<'a> {
    state: &'a NcmSyncState,
}

impl<'a> Drop for SyncCancelGuard<'a> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.active.lock() {
            *guard = None;
        }
    }
}

impl NcmSyncState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Daftarkan token pembatalan baru. Menolak bila sudah ada sync lain berjalan.
    pub fn start(&self) -> Result<(CancellationToken, SyncCancelGuard<'_>), String> {
        let mut guard = self.active.lock().map_err(|e| format!("Lock error: {e}"))?;
        if guard.is_some() {
            return Err("Proses NCM Sync lain sedang berjalan. Tunggu selesai atau batalkan dulu.".to_string());
        }
        let token = CancellationToken::new();
        *guard = Some(token.clone());
        Ok((token, SyncCancelGuard { state: self }))
    }

    pub fn cancel(&self) -> bool {
        if let Ok(guard) = self.active.lock() {
            if let Some(ref token) = *guard {
                token.cancel();
                return true;
            }
        }
        false
    }
}

// ─── Kredensial Koneksi Perangkat Lokal ───────────────────────────────────────

pub struct DeviceCredentials {
    pub password: Option<Zeroizing<String>>,
    pub passphrase: Option<Zeroizing<String>>,
    pub enable_password: Option<Zeroizing<String>>,
}

#[derive(Debug, Clone)]
pub struct CommandStep {
    pub kind: String,
    pub command: String,
    pub timeout_secs: u64,
    pub is_critical: bool,
}

#[derive(Debug, Clone)]
pub struct CommandPlan {
    pub ncm_vendor: String,
    pub preflight: Option<String>,
    pub steps: Vec<CommandStep>,
}

pub struct CollectedOutputs {
    pub ncm_vendor: String,
    pub collected_at: String,
    pub payloads: BTreeMap<String, String>,
    pub commands_run: Vec<String>,
    pub warnings: Vec<String>,
}

// ─── Whitelist Read-Only & Matriks Vendor ──────────────────────────────────────

/// Memastikan hanya perintah baca (read-only) dalam whitelist yang boleh dikirim ke perangkat.
pub fn validate_readonly_command(cmd: &str) -> Result<(), String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err("Perintah kosong ditolak".to_string());
    }
    if trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains(';')
        || trimmed.contains("&&")
        || trimmed.contains("||")
        || trimmed.contains('`')
        || trimmed.contains("$(")
        || trimmed.contains('>')
    {
        return Err(format!("Perintah ditolak (operator terlarang): {trimmed}"));
    }

    let lower = trimmed.to_ascii_lowercase();

    // Validasi pipe `|`: hanya izinkan `| no-more` di akhir untuk Juniper
    if let Some((left, right)) = lower.split_once('|') {
        if right.trim() != "no-more" || left.contains('|') {
            return Err(format!("Perintah ditolak (pipe tidak diizinkan): {trimmed}"));
        }
    }

    // Blacklist defensif substring perintah tulis/destruktif
    let forbidden_substrings = [
        "configure",
        "conf t",
        "conf term",
        "erase",
        "reload",
        "shutdown",
        "factory",
        "rollback",
    ];
    for pat in forbidden_substrings {
        if lower.contains(pat) {
            return Err(format!("Perintah konfigurasi/destruktif ditolak ({pat}): {trimmed}"));
        }
    }

    // Blacklist kata utuh (dipisah spasi, `/`, atau `|`)
    let forbidden_words = [
        "write", "wr", "delete", "del", "copy", "format", "reboot", "reset", "commit", "clear",
        "debug", "undebug", "set", "no",
    ];
    let is_juniper_preflight = lower == "set cli screen-length 0";
    if !is_juniper_preflight {
        for word in lower.split(|c: char| c.is_whitespace() || c == '/' || c == '|') {
            if !word.is_empty() && forbidden_words.contains(&word) {
                return Err(format!("Perintah ditolak oleh whitelist read-only ({word}): {trimmed}"));
            }
        }
    }

    let allowed = lower == "terminal length 0"
        || lower == "set cli screen-length 0"
        || lower.starts_with("show ")
        || lower.starts_with("/export")
        || lower.starts_with("/interface ")
        || lower.starts_with("/ip ");

    if !allowed {
        return Err(format!("Perintah di luar whitelist read-only: {trimmed}"));
    }

    Ok(())
}

/// Cek apakah vendor merujuk pada keluarga MikroTik RouterOS.
pub fn is_mikrotik_vendor(vendor: &str) -> bool {
    matches!(
        vendor.trim().to_ascii_lowercase().as_str(),
        "mikrotik" | "mikrotik6" | "mikrotik7" | "mikrotik_v6" | "mikrotik_v7"
    )
}

/// Tambahkan suffix SSH PTY MikroTik `+ct200w` saat koneksi headless sync jika belum ada `+`:
/// `+c` menonaktifkan warna ANSI, `+t` menonaktifkan auto-detect terminal `ESC[6n`,
/// `200w` menetapkan lebar 200 kolom agar `/export terse` tidak terpotong di 80 kolom.
pub fn effective_headless_ssh_username(username: &str, vendor: &str) -> String {
    let trimmed = username.trim();
    if is_mikrotik_vendor(vendor) && !trimmed.is_empty() && !trimmed.contains('+') {
        format!("{trimmed}+ct200w")
    } else {
        username.to_string()
    }
}

/// Pilih vendor efektif dari profil lokal dan vendor device NCM ter-link.
/// Bila profil masih `auto` / `generic` / `mikrotik` / `juniper` generik, prioritaskan slug spesifik dari NCM.
pub fn select_effective_vendor<'a>(
    profile_vendor: Option<&'a str>,
    ncm_device_vendor: Option<&'a str>,
) -> Option<&'a str> {
    let p_clean = profile_vendor.map(str::trim).filter(|s| !s.is_empty());
    let n_clean = ncm_device_vendor.map(str::trim).filter(|s| !s.is_empty());

    match p_clean {
        None => n_clean,
        Some(pv) => {
            let p_low = pv.to_ascii_lowercase();
            if p_low == "auto" || p_low == "generic" {
                return n_clean.or(Some(pv));
            }
            if p_low == "mikrotik" {
                if let Some(nv) = n_clean {
                    if is_mikrotik_vendor(nv) {
                        return Some(nv);
                    }
                }
            }
            if matches!(p_low.as_str(), "juniper" | "juniper_junos") {
                if let Some(nv) = n_clean {
                    if nv.eq_ignore_ascii_case("juniper_ex") {
                        return Some(nv);
                    }
                }
            }
            Some(pv)
        }
    }
}

/// Konversi vendor profil/NCM ke slug kanonik `PARSER_VENDORS` di NCM
/// (`mikrotik6`, `mikrotik7`, `ciscoios`, `cisconxos`, `juniper`, `juniper_ex`).
pub fn resolve_ncm_vendor(profile_vendor: Option<&str>) -> String {
    match profile_vendor
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "mikrotik6" | "mikrotik_v6" => "mikrotik6".to_string(),
        "mikrotik7" | "mikrotik_v7" | "mikrotik" => "mikrotik7".to_string(),
        "cisconxos" | "cisco_nxos" => "cisconxos".to_string(),
        "juniper_ex" => "juniper_ex".to_string(),
        "juniper" | "juniper_junos" => "juniper".to_string(),
        _ => "ciscoios".to_string(),
    }
}

/// Bangun daftar command read-only sesuai vendor dan jenis data yang dipilih pengguna.
pub fn build_command_plan(profile_vendor: Option<&str>, kinds: &[String]) -> Result<CommandPlan, String> {
    let ncm_vendor = resolve_ncm_vendor(profile_vendor);
    let wanted: Vec<String> = if kinds.is_empty() {
        vec![
            "config".to_string(),
            "status".to_string(),
            "neighbors".to_string(),
            "mac".to_string(),
            "arp".to_string(),
        ]
    } else {
        kinds.iter().map(|k| k.trim().to_ascii_lowercase()).collect()
    };

    let (preflight, mapping): (Option<&str>, [(&str, &str, u64, bool); 5]) =
        match ncm_vendor.as_str() {
            "cisconxos" => (
                Some("terminal length 0"),
                [
                    ("config", "show running-config", 45, true),
                    ("status", "show interface status", 15, false),
                    ("neighbors", "show lldp neighbors detail", 15, false),
                    ("mac", "show mac address-table", 20, false),
                    ("arp", "show ip arp", 15, false),
                ],
            ),
            "mikrotik6" | "mikrotik7" => (
                None,
                [
                    ("config", "/export terse", 45, true),
                    ("status", "/interface print detail without-paging", 15, false),
                    ("neighbors", "/ip neighbor print detail without-paging", 15, false),
                    ("mac", "/interface bridge host print without-paging", 20, false),
                    ("arp", "/ip arp print without-paging", 15, false),
                ],
            ),
            "juniper" | "juniper_ex" => (
                Some("set cli screen-length 0"),
                [
                    ("config", "show configuration | no-more", 45, true),
                    ("status", "show interfaces terse", 15, false),
                    ("neighbors", "show lldp neighbors", 15, false),
                    ("mac", "show ethernet-switching table | no-more", 20, false),
                    ("arp", "show arp no-resolve | no-more", 15, false),
                ],
            ),
            _ => (
                Some("terminal length 0"),
                [
                    ("config", "show running-config", 45, true),
                    ("status", "show interfaces status", 15, false),
                    ("neighbors", "show cdp neighbors detail", 15, false),
                    ("mac", "show mac address-table", 20, false),
                    ("arp", "show ip arp", 15, false),
                ],
            ),
        };

    if let Some(pre) = preflight {
        validate_readonly_command(pre)?;
    }

    let mut steps = Vec::new();
    for (kind, cmd, timeout_secs, is_critical) in mapping {
        if wanted.iter().any(|w| w == kind) {
            validate_readonly_command(cmd)?;
            steps.push(CommandStep {
                kind: kind.to_string(),
                command: cmd.to_string(),
                timeout_secs,
                is_critical,
            });
        }
    }

    if steps.is_empty() {
        return Err("Minimal 1 jenis data NCM harus dipilih (config/status/neighbors/mac/arp).".to_string());
    }

    Ok(CommandPlan {
        ncm_vendor,
        preflight: preflight.map(str::to_string),
        steps,
    })
}

// ─── Pembersih Output & Deteksi Error CLI ─────────────────────────────────────

/// Hapus sekuens ANSI/VT100 (CSI, OSC, control chars) dari stream terminal mentah.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1B {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI sequence: ESC [ ... <final byte 0x40..=0x7E>
                i += 2;
                while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // OSC sequence: ESC ] ... (BEL | ESC \)
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            } else if i + 1 < bytes.len()
                && matches!(bytes[i + 1], b'(' | b')' | b'*' | b'+')
            {
                // Character set designation sequences: ESC ( B, ESC ) 0, dll.
                i += if i + 2 < bytes.len() { 3 } else { 2 };
                continue;
            } else if i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if matches!(b, 0x00 | 0x07 | 0x0E | 0x0F) {
            i += 1;
            continue;
        }
        // Salin karakter UTF-8 valid
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }

    out
}

/// Ambil baris terakhir yang tidak kosong (aman terhadap trailing `\r`, `\n`, dan spasi).
fn last_non_empty_line(text: &str) -> Option<&str> {
    text.rsplit('\n').map(str::trim).find(|l| !l.is_empty())
}

/// Format cuplikan beberapa baris terakhir buffer yang tidak kosong untuk pesan diagnosis timeout.
fn format_buffer_tail(text: &str, max_lines: usize, max_chars: usize) -> Option<String> {
    let tail_lines: Vec<&str> = text
        .rsplit('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(max_lines)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    if tail_lines.is_empty() {
        return None;
    }

    let joined = tail_lines.join("\n");
    if joined.chars().count() > max_chars {
        let mut s: String = joined.chars().take(max_chars.saturating_sub(3)).collect();
        s.push_str("...");
        Some(s)
    } else {
        Some(joined)
    }
}

/// Cek apakah baris adalah CLI prompt Cisco/Juniper (`Router>`, `Switch#`) atau MikroTik (`[user@host] >`).
fn is_any_cli_prompt(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_cli_prompt_with_suffix(trimmed, '>') || is_cli_prompt_with_suffix(trimmed, '#') {
        return true;
    }
    // MikroTik RouterOS: `[admin@MikroTik] >`
    if trimmed.starts_with('[') && (trimmed.ends_with("] >") || trimmed.ends_with("]#") || trimmed.ends_with("]>")) {
        return true;
    }
    false
}

/// Normalkan output terminal: buang ANSI escape, `\r`, baris echo perintah, dan prompt penutup.
pub fn clean_cli_output(raw: &str, sent_cmd: &str) -> String {
    let stripped = strip_ansi(raw);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();

    while matches!(lines.first(), Some(l) if l.trim().is_empty() || is_any_cli_prompt(l)) {
        lines.remove(0);
    }

    let cmd_trim = sent_cmd.trim();
    if let Some(first) = lines.first() {
        let first_trim = first.trim();
        let is_echo = first_trim.eq_ignore_ascii_case(cmd_trim)
            || (first_trim.len() > cmd_trim.len()
                && first_trim.to_ascii_lowercase().ends_with(&cmd_trim.to_ascii_lowercase())
                && {
                    let prefix = first_trim[..first_trim.len() - cmd_trim.len()].trim();
                    is_any_cli_prompt(prefix)
                });
        if is_echo {
            lines.remove(0);
        }
    }

    while matches!(lines.first(), Some(l) if l.trim().is_empty()) {
        lines.remove(0);
    }
    while matches!(lines.last(), Some(l) if l.trim().is_empty()) {
        lines.pop();
    }
    while matches!(lines.last(), Some(l) if is_any_cli_prompt(l)) {
        lines.pop();
        while matches!(lines.last(), Some(l) if l.trim().is_empty()) {
            lines.pop();
        }
    }

    lines.join("\n")
}

/// Deteksi pesan error CLI Cisco/MikroTik/Juniper atau pagination `--More--` macet.
/// Mengembalikan `Some((alasan_singkat, potongan_teks_error))`.
pub fn detect_cli_error(cleaned: &str) -> Option<(String, String)> {
    let lines: Vec<&str> = cleaned.lines().collect();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();

        if lower.contains("--more--") || lower.contains("---(more") {
            let snippet = build_error_snippet(&lines, idx);
            return Some((
                "Output terpotong oleh paging (--More--) karena terminal length 0 tidak aktif.".to_string(),
                snippet,
            ));
        }

        if trimmed.starts_with('%') {
            let cisco_patterns = [
                "% invalid input detected",
                "% ambiguous command",
                "% incomplete command",
                "% authorization failed",
                "% command authorization failed",
                "% unknown command",
                "% lldp is not enabled",
                "% cdp is not enabled",
                "% error",
            ];
            if cisco_patterns.iter().any(|p| lower.starts_with(p) || lower.contains(p)) {
                let snippet = build_error_snippet(&lines, idx);
                return Some((format!("Perangkat mengembalikan error CLI: {trimmed}"), snippet));
            }
        }

        let other_patterns = [
            "bad command name",
            "syntax error",
            "expected end of command",
            "unknown command",
        ];
        if other_patterns.iter().any(|p| lower.starts_with(p)) {
            let snippet = build_error_snippet(&lines, idx);
            return Some((format!("Perangkat mengembalikan error CLI: {trimmed}"), snippet));
        }
    }

    None
}

fn build_error_snippet(lines: &[&str], err_idx: usize) -> String {
    let start = err_idx.saturating_sub(1);
    let end = (err_idx + 2).min(lines.len());
    let joined = lines[start..end].join("\n");
    if joined.chars().count() > 240 {
        let mut s: String = joined.chars().take(237).collect();
        s.push_str("...");
        s
    } else {
        joined
    }
}

// ─── Transport Headless (SSH / Legacy SSH / Telnet / Mock) ────────────────────

pub enum HeadlessConn {
    Russh {
        handle: russh::client::Handle<ClientHandler>,
        channel: russh::Channel<russh::client::Msg>,
    },
    LegacySsh {
        writer: Arc<Mutex<Box<dyn Write + Send>>>,
        rx: mpsc::UnboundedReceiver<Vec<u8>>,
        child: Arc<Mutex<Box<dyn portable_pty::Child + Send>>>,
        _master: Box<dyn portable_pty::MasterPty + Send>,
    },
    Telnet {
        reader: OwnedReadHalf,
        writer: OwnedWriteHalf,
        parser: IacParser,
    },
    #[cfg(test)]
    Mock(MockTransport),
}

#[cfg(test)]
pub struct MockTransport {
    pub sent_commands: Vec<String>,
    pub responses: Vec<String>,
    pub cursor: usize,
    pub closed: bool,
}

impl HeadlessConn {
    async fn write_bytes(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            HeadlessConn::Russh { channel, .. } => channel
                .data(data)
                .await
                .map_err(|e| format!("Gagal mengirim data ke SSH: {e}")),
            HeadlessConn::LegacySsh { writer, .. } => {
                let mut w = writer.lock().map_err(|e| format!("PTY writer lock: {e}"))?;
                w.write_all(data)
                    .map_err(|e| format!("Gagal menulis ke PTY SSH: {e}"))?;
                w.flush().ok();
                Ok(())
            }
            HeadlessConn::Telnet { writer, .. } => {
                let escaped = escape_iac(data);
                writer
                    .write_all(&escaped)
                    .await
                    .map_err(|e| format!("Gagal menulis ke Telnet: {e}"))
            }
            #[cfg(test)]
            HeadlessConn::Mock(m) => {
                let s = String::from_utf8_lossy(data).trim().to_string();
                if !s.is_empty() {
                    m.sent_commands.push(s);
                }
                Ok(())
            }
        }
    }

    async fn read_chunk(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, String> {
        match self {
            HeadlessConn::Russh { channel, .. } => {
                tokio::select! {
                    _ = cancel.cancelled() => Err("Sinkronisasi dibatalkan oleh pengguna.".to_string()),
                    _ = tokio::time::sleep(timeout) => Ok(None),
                    msg = channel.wait() => match msg {
                        Some(ChannelMsg::Data { data }) => Ok(Some(data.to_vec())),
                        Some(ChannelMsg::ExtendedData { data, .. }) => Ok(Some(data.to_vec())),
                        Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => Err("Koneksi SSH ditutup oleh perangkat.".to_string()),
                        _ => Ok(Some(Vec::new())),
                    }
                }
            }
            HeadlessConn::LegacySsh { rx, .. } => {
                tokio::select! {
                    _ = cancel.cancelled() => Err("Sinkronisasi dibatalkan oleh pengguna.".to_string()),
                    _ = tokio::time::sleep(timeout) => Ok(None),
                    chunk = rx.recv() => match chunk {
                        Some(bytes) if bytes.is_empty() => Err("Koneksi SSH legacy ditutup oleh perangkat.".to_string()),
                        Some(bytes) => Ok(Some(bytes)),
                        None => Err("Koneksi SSH legacy ditutup oleh perangkat.".to_string()),
                    }
                }
            }
            HeadlessConn::Telnet { reader, writer, parser } => {
                let mut buf = [0u8; 4096];
                tokio::select! {
                    _ = cancel.cancelled() => Err("Sinkronisasi dibatalkan oleh pengguna.".to_string()),
                    _ = tokio::time::sleep(timeout) => Ok(None),
                    res = reader.read(&mut buf) => match res {
                        Ok(0) => Err("Koneksi Telnet ditutup oleh perangkat.".to_string()),
                        Err(e) => Err(format!("Error baca Telnet: {e}")),
                        Ok(n) => {
                            let (data, replies) = parser.feed(&buf[..n]);
                            if !replies.is_empty() {
                                let _ = writer.write_all(&replies).await;
                            }
                            Ok(Some(data))
                        }
                    }
                }
            }
            #[cfg(test)]
            HeadlessConn::Mock(m) => {
                if cancel.is_cancelled() {
                    return Err("Sinkronisasi dibatalkan oleh pengguna.".to_string());
                }
                if m.cursor < m.responses.len() {
                    let next = m.responses[m.cursor].as_bytes().to_vec();
                    m.cursor += 1;
                    Ok(Some(next))
                } else {
                    Ok(None)
                }
            }
        }
    }

    async fn close(mut self) {
        let _ = self.write_bytes(b"exit\r").await;
        match self {
            HeadlessConn::Russh { handle, .. } => {
                let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
            }
            HeadlessConn::LegacySsh { child, .. } => {
                if let Ok(mut c) = child.lock() {
                    let _ = c.kill();
                }
            }
            HeadlessConn::Telnet { mut writer, .. } => {
                let _ = writer.shutdown().await;
            }
            #[cfg(test)]
            HeadlessConn::Mock(mut m) => {
                m.closed = true;
            }
        }
    }
}

/// Buka koneksi headless SSH / Legacy SSH / Telnet tanpa membuka tab terminal UI.
pub async fn connect_headless(
    profile: &Profile,
    ncm_vendor: &str,
    creds: &DeviceCredentials,
    known_hosts_path: PathBuf,
    cancel: &CancellationToken,
) -> Result<(HeadlessConn, Vec<u8>), String> {
    match profile.protocol.as_str() {
        "ssh" => {
            let auth = match profile.auth_method.as_str() {
                "password" => {
                    let pw = creds
                        .password
                        .as_ref()
                        .filter(|p| !p.is_empty())
                        .ok_or_else(|| {
                            format!(
                                "Profil \"{}\" belum memiliki password SSH tersimpan di keyring.",
                                profile.name
                            )
                        })?;
                    SshAuth::Password(pw.to_string())
                }
                "key" => SshAuth::Key {
                    key_path: profile.key_path.clone(),
                    passphrase: creds.passphrase.as_ref().map(|p| p.to_string()),
                },
                other => return Err(format!("Metode autentikasi SSH tidak didukung: {other}")),
            };

            let params = SshParams {
                host: profile.host.clone(),
                port: profile.port,
                username: effective_headless_ssh_username(&profile.username, ncm_vendor),
                auth,
                enable_password: creds.enable_password.as_ref().map(|p| p.to_string()),
            };

            if profile.legacy_mode {
                open_legacy_ssh_headless(&params, known_hosts_path, cancel).await
            } else {
                match tokio::select! {
                    _ = cancel.cancelled() => Err("Sinkronisasi dibatalkan oleh pengguna.".to_string()),
                    res = open_headless_channel(&params, known_hosts_path.clone(), "vt100", 200, 24) => res,
                } {
                    Ok((handle, channel, _)) => {
                        Ok((HeadlessConn::Russh { handle, channel }, Vec::new()))
                    }
                    Err(err) if crate::commands::is_legacy_ssh_error(&err) => {
                        open_legacy_ssh_headless(&params, known_hosts_path, cancel).await
                    }
                    Err(err) => Err(err),
                }
            }
        }
        "telnet" => open_telnet_headless(profile, creds, cancel).await,
        other => Err(format!(
            "Protokol \"{other}\" tidak didukung untuk NCM Sync (hanya SSH & Telnet)."
        )),
    }
}

async fn open_legacy_ssh_headless(
    params: &SshParams,
    known_hosts_path: PathBuf,
    cancel: &CancellationToken,
) -> Result<(HeadlessConn, Vec<u8>), String> {
    let password = match &params.auth {
        SshAuth::Password(p) => Some(Zeroizing::new(p.clone())),
        SshAuth::Key { .. } => None,
    };

    let mut cmd = CommandBuilder::new("ssh");
    cmd.env("TERM", "vt100");
    cmd.arg("-tt");
    cmd.arg("-o");
    cmd.arg("StrictHostKeyChecking=accept-new");
    cmd.arg("-o");
    cmd.arg(format!("UserKnownHostsFile={}", known_hosts_path.display()));
    cmd.arg("-o");
    cmd.arg(
        "KexAlgorithms=+diffie-hellman-group1-sha1,diffie-hellman-group14-sha1,\
         diffie-hellman-group14-sha256,diffie-hellman-group-exchange-sha256",
    );
    let key_algos = legacy_key_algorithms();
    cmd.arg("-o");
    cmd.arg(format!("HostKeyAlgorithms={key_algos}"));
    cmd.arg("-o");
    cmd.arg("Ciphers=+aes128-cbc,aes256-cbc,3des-cbc,aes128-ctr,aes256-ctr");
    cmd.arg("-o");
    cmd.arg(format!("PubkeyAcceptedAlgorithms={key_algos}"));
    cmd.arg("-o");
    cmd.arg("ConnectTimeout=20");
    cmd.arg("-o");
    cmd.arg("NumberOfPasswordPrompts=1");
    cmd.arg("-o");
    cmd.arg("LogLevel=ERROR");
    cmd.arg("-p");
    cmd.arg(params.port.to_string());

    if let SshAuth::Key { ref key_path, .. } = params.auth {
        cmd.arg("-i");
        cmd.arg(key_path);
        cmd.arg("-o");
        cmd.arg("PasswordAuthentication=no");
    }

    cmd.arg(format!("{}@{}", params.username, params.host));

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Gagal membuat PTY headless: {e}"))?;

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("Gagal menjalankan ssh: {e}"))?;
    let child_arc: Arc<Mutex<Box<dyn portable_pty::Child + Send>>> = Arc::new(Mutex::new(child));

    let writer_raw = pair
        .master
        .take_writer()
        .map_err(|e| format!("Gagal mengambil PTY writer: {e}"))?;
    let writer = Arc::new(Mutex::new(writer_raw));

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("Gagal mengambil PTY reader: {e}"))?;

    let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(Vec::new());
                    break;
                }
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut conn = HeadlessConn::LegacySsh {
        writer,
        rx,
        child: child_arc,
        _master: pair.master,
    };

    // Jika pakai password auth, tunggu prompt password SSH terlebih dulu sebelum mengembalikan stream CLI
    if let Some(ref pw) = password {
        let mut login_buf = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let now = Instant::now();
            if now >= deadline {
                conn.close().await;
                return Err("Timeout menunggu prompt login SSH dari perangkat.".to_string());
            }
            let chunk = match conn.read_chunk(deadline - now, cancel).await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    conn.close().await;
                    return Err("Timeout menunggu prompt login SSH dari perangkat.".to_string());
                }
                Err(e) => {
                    conn.close().await;
                    return Err(e);
                }
            };
            login_buf.extend_from_slice(&chunk);
            let text = strip_ansi(&String::from_utf8_lossy(&login_buf));
            let lower = text.to_ascii_lowercase();

            if let Some(ssh_err) = detect_ssh_fatal_error(&lower) {
                conn.close().await;
                return Err(ssh_err);
            }

            if lower.contains("password:")
                || lower.contains("password for")
                || lower.contains("'s password")
            {
                let mut payload = pw.as_bytes().to_vec();
                payload.push(b'\r');
                conn.write_bytes(&payload).await?;
                break;
            }
        }
    }

    Ok((conn, Vec::new()))
}

fn detect_ssh_fatal_error(lower: &str) -> Option<String> {
    if lower.contains("host identification has changed") || lower.contains("offending") {
        return Some("Host key SSH berubah (kemungkinan MITM) — koneksi ditolak.".to_string());
    }
    if lower.contains("permission denied") {
        return Some("Autentikasi SSH ditolak (Permission denied).".to_string());
    }
    if lower.contains("connection refused") {
        return Some("Koneksi SSH ditolak oleh host (Connection refused).".to_string());
    }
    if lower.contains("connection timed out") || lower.contains("operation timed out") {
        return Some("Koneksi SSH timeout.".to_string());
    }
    if lower.contains("no route to host") {
        return Some("Tidak ada rute jaringan ke host (No route to host).".to_string());
    }
    if lower.contains("bad key types") {
        return Some(format!("Error kompatibilitas OpenSSH: {}", lower.trim()));
    }
    None
}

async fn open_telnet_headless(
    profile: &Profile,
    creds: &DeviceCredentials,
    cancel: &CancellationToken,
) -> Result<(HeadlessConn, Vec<u8>), String> {
    let stream = tokio::select! {
        _ = cancel.cancelled() => return Err("Sinkronisasi dibatalkan oleh pengguna.".to_string()),
        res = tokio::time::timeout(
            Duration::from_secs(15),
            TcpStream::connect((profile.host.as_str(), profile.port)),
        ) => {
            res.map_err(|_| "Koneksi Telnet timeout (15 detik).".to_string())?
               .map_err(|e| format!("Koneksi Telnet gagal: {e}"))?
        }
    };
    stream.set_nodelay(true).ok();
    let (reader, mut writer) = stream.into_split();

    let hello = [IAC, DO, OPT_SGA, IAC, DO, OPT_ECHO, IAC, WILL, OPT_NAWS];
    writer
        .write_all(&hello)
        .await
        .map_err(|e| format!("Gagal negosiasi awal Telnet: {e}"))?;

    let mut conn = HeadlessConn::Telnet {
        reader,
        writer,
        parser: IacParser::new(),
    };

    let has_user = !profile.username.trim().is_empty();
    let has_pass = creds.password.as_ref().is_some_and(|p| !p.is_empty());

    if !has_user && !has_pass {
        return Ok((conn, Vec::new()));
    }

    // Auto-login Telnet sampai melewati Username & Password (atau langsung prompt CLI)
    let mut acc = Vec::new();
    let mut sent_user = !has_user;
    let mut sent_pass = !has_pass;
    let deadline = Instant::now() + Duration::from_secs(20);

    while !sent_user || !sent_pass {
        let now = Instant::now();
        if now >= deadline {
            conn.close().await;
            return Err("Timeout saat auto-login Telnet.".to_string());
        }
        let chunk = conn.read_chunk(deadline - now, cancel).await?;
        if let Some(bytes) = chunk {
            acc.extend_from_slice(&bytes);
            let text = strip_ansi(&String::from_utf8_lossy(&acc))
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            let lower = text.to_ascii_lowercase();
            let last_line = text.rsplit('\n').map(str::trim).find(|l| !l.is_empty()).unwrap_or("");

            // Jika ternyata perangkat langsung masuk ke prompt tanpa login
            if is_any_cli_prompt(last_line) {
                return Ok((conn, acc));
            }

            if !sent_user
                && (lower.contains("username:")
                    || lower.contains("login:")
                    || lower.contains("user:"))
            {
                let mut payload = profile.username.as_bytes().to_vec();
                payload.push(b'\r');
                conn.write_bytes(&payload).await?;
                sent_user = true;
                acc.clear();
            } else if !sent_pass && (lower.contains("password:") || lower.contains("pass:")) {
                if let Some(ref pw) = creds.password {
                    let mut payload = pw.as_bytes().to_vec();
                    payload.push(b'\r');
                    conn.write_bytes(&payload).await?;
                }
                sent_pass = true;
                acc.clear();
            }
        } else {
            conn.close().await;
            return Err("Timeout menunggu prompt login Telnet.".to_string());
        }
    }

    Ok((conn, Vec::new()))
}

// ─── Collector Runner (Pre-Flight + Auto-Enable + Fail-Fast Loop) ──────────────

/// Jalankan pre-flight (`>` / `#` → Auto-Enable → `terminal length 0`) dan seluruh command
/// pada `plan` menggunakan koneksi `HeadlessConn` apa pun (nyata atau mock untuk unit test).
pub async fn collect_device_outputs_with_conn<F>(
    mut conn: HeadlessConn,
    initial_bytes: Vec<u8>,
    ncm_vendor: &str,
    plan: &CommandPlan,
    enable_password: Option<&Zeroizing<String>>,
    strict: bool,
    profile_id: &str,
    cancel: &CancellationToken,
    mut on_progress: F,
) -> Result<CollectedOutputs, (String, Option<String>, Option<String>)>
where
    F: FnMut(SyncProgressEvent),
{
    let is_cisco = matches!(ncm_vendor, "ciscoios" | "cisconxos" | "cisco_nxos");

    // 1. Tunggu prompt CLI awal dari perangkat
    let initial_prompt = match wait_for_initial_prompt(&mut conn, initial_bytes, cancel).await {
        Ok(p) => p,
        Err((e, snippet)) => {
            conn.close().await;
            return Err((e, Some("preflight".to_string()), snippet));
        }
    };

    // 2. Tangani Cisco Auto-Enable (D-36 & akun privilege level 5 `#` yang tetap butuh `enable`)
    let active_prompt = if is_cisco {
        if let Some(epw) = enable_password.filter(|p| !p.is_empty()) {
            on_progress(SyncProgressEvent::Enabling {
                profile_id: profile_id.to_string(),
            });
            match run_cisco_auto_enable(&mut conn, epw, cancel).await {
                Ok(p) => p,
                Err(e) => {
                    conn.close().await;
                    return Err((e, Some("enable".to_string()), None));
                }
            }
        } else if initial_prompt.ends_with('>') {
            conn.close().await;
            return Err((
                "Perangkat berada di mode User-Exec (`>`) tetapi profil belum memiliki Enable Password.".to_string(),
                Some("enable".to_string()),
                Some(initial_prompt),
            ));
        } else {
            initial_prompt
        }
    } else {
        initial_prompt
    };

    // 3. Jalankan perintah pre-flight (mis. `terminal length 0` atau `set cli screen-length 0`)
    if let Some(ref pre_cmd) = plan.preflight {
        if let Err(e) = validate_readonly_command(pre_cmd) {
            conn.close().await;
            return Err((e, Some("preflight".to_string()), None));
        }
        match execute_single_command(&mut conn, pre_cmd, &active_prompt, PREFLIGHT_TIMEOUT_SECS, cancel).await {
            Ok((cleaned, _raw_len)) => {
                if let Some((reason, snippet)) = detect_cli_error(&cleaned) {
                    conn.close().await;
                    return Err((
                        format!("Pre-flight `{pre_cmd}` gagal: {reason}"),
                        Some("preflight".to_string()),
                        Some(snippet),
                    ));
                }
            }
            Err((reason, snippet)) => {
                conn.close().await;
                return Err((
                    format!("Pre-flight `{pre_cmd}` gagal: {reason}"),
                    Some("preflight".to_string()),
                    snippet,
                ));
            }
        }
    }

    // 4. Loop eksekusi berurutan per command dengan aturan Fail-Fast
    let mut payloads = BTreeMap::new();
    let mut commands_run = Vec::new();
    if let Some(ref pre) = plan.preflight {
        commands_run.push(pre.clone());
    }
    let mut warnings = Vec::new();
    let total = plan.steps.len();

    for (idx, step) in plan.steps.iter().enumerate() {
        if cancel.is_cancelled() {
            conn.close().await;
            return Err(("Sinkronisasi dibatalkan oleh pengguna.".to_string(), None, None));
        }

        if let Err(e) = validate_readonly_command(&step.command) {
            conn.close().await;
            return Err((e, Some(step.kind.clone()), None));
        }

        on_progress(SyncProgressEvent::RunningCommand {
            profile_id: profile_id.to_string(),
            kind: step.kind.clone(),
            command: step.command.clone(),
            index: idx + 1,
            total,
        });

        let started = Instant::now();
        let exec_res = execute_single_command(
            &mut conn,
            &step.command,
            &active_prompt,
            step.timeout_secs,
            cancel,
        )
        .await;
        let duration_ms = started.elapsed().as_millis() as u64;

        match exec_res {
            Ok((cleaned, _raw_bytes)) => {
                if let Some((err_msg, snippet)) = detect_cli_error(&cleaned) {
                    if strict || step.is_critical {
                        on_progress(SyncProgressEvent::CommandError {
                            profile_id: profile_id.to_string(),
                            kind: step.kind.clone(),
                            command: step.command.clone(),
                            message: err_msg.clone(),
                            snippet: snippet.clone(),
                        });
                        on_progress(SyncProgressEvent::Aborted {
                            profile_id: profile_id.to_string(),
                            reason: err_msg.clone(),
                        });
                        conn.close().await;
                        return Err((err_msg, Some(step.kind.clone()), Some(snippet)));
                    } else {
                        let warn_text = format!("[{}] {}: {}", step.kind, step.command, err_msg);
                        warnings.push(warn_text);
                        on_progress(SyncProgressEvent::CommandWarning {
                            profile_id: profile_id.to_string(),
                            kind: step.kind.clone(),
                            command: step.command.clone(),
                            message: err_msg,
                            snippet,
                        });
                        continue;
                    }
                }

                if cleaned.trim().is_empty() {
                    let empty_msg = format!("Output perintah `{}` kosong.", step.command);
                    if strict || step.is_critical {
                        on_progress(SyncProgressEvent::CommandError {
                            profile_id: profile_id.to_string(),
                            kind: step.kind.clone(),
                            command: step.command.clone(),
                            message: empty_msg.clone(),
                            snippet: String::new(),
                        });
                        on_progress(SyncProgressEvent::Aborted {
                            profile_id: profile_id.to_string(),
                            reason: empty_msg.clone(),
                        });
                        conn.close().await;
                        return Err((empty_msg, Some(step.kind.clone()), None));
                    } else {
                        warnings.push(empty_msg.clone());
                        on_progress(SyncProgressEvent::CommandWarning {
                            profile_id: profile_id.to_string(),
                            kind: step.kind.clone(),
                            command: step.command.clone(),
                            message: empty_msg,
                            snippet: String::new(),
                        });
                        continue;
                    }
                }

                let bytes = cleaned.len();
                commands_run.push(step.command.clone());
                payloads.insert(step.kind.clone(), cleaned);
                on_progress(SyncProgressEvent::CommandOk {
                    profile_id: profile_id.to_string(),
                    kind: step.kind.clone(),
                    command: step.command.clone(),
                    bytes,
                    duration_ms,
                });
            }
            Err((err_msg, snippet)) => {
                if strict || step.is_critical || cancel.is_cancelled() {
                    on_progress(SyncProgressEvent::CommandError {
                        profile_id: profile_id.to_string(),
                        kind: step.kind.clone(),
                        command: step.command.clone(),
                        message: err_msg.clone(),
                        snippet: snippet.clone().unwrap_or_default(),
                    });
                    on_progress(SyncProgressEvent::Aborted {
                        profile_id: profile_id.to_string(),
                        reason: err_msg.clone(),
                    });
                    conn.close().await;
                    return Err((err_msg, Some(step.kind.clone()), snippet));
                } else {
                    let warn_text = format!("[{}] {}: {}", step.kind, step.command, err_msg);
                    warnings.push(warn_text);
                    on_progress(SyncProgressEvent::CommandWarning {
                        profile_id: profile_id.to_string(),
                        kind: step.kind.clone(),
                        command: step.command.clone(),
                        message: err_msg,
                        snippet: snippet.unwrap_or_default(),
                    });
                }
            }
        }
    }

    conn.close().await;

    if payloads.is_empty() {
        return Err((
            "Tidak ada payload valid yang berhasil dikumpulkan untuk dikirim ke NCM.".to_string(),
            None,
            None,
        ));
    }

    Ok(CollectedOutputs {
        ncm_vendor: plan.ncm_vendor.clone(),
        collected_at: now_iso8601_utc(),
        payloads,
        commands_run,
        warnings,
    })
}

fn build_initial_prompt_timeout_err(text: &str) -> (String, Option<String>) {
    let tail = format_buffer_tail(text, 4, 240);
    let msg = match tail.as_deref() {
        Some(t) => {
            let inline = t.replace('\n', " | ");
            let preview: String = if inline.chars().count() > 120 {
                let mut s: String = inline.chars().take(117).collect();
                s.push_str("...");
                s
            } else {
                inline
            };
            format!("Timeout menunggu CLI prompt awal dari perangkat. Tail: {preview}")
        }
        None => "Timeout menunggu CLI prompt awal dari perangkat.".to_string(),
    };
    (msg, tail)
}

async fn wait_for_initial_prompt(
    conn: &mut HeadlessConn,
    initial_bytes: Vec<u8>,
    cancel: &CancellationToken,
) -> Result<String, (String, Option<String>)> {
    let mut raw = initial_bytes;
    let mut sent_wake = false;
    let deadline = Instant::now() + Duration::from_secs(PREFLIGHT_TIMEOUT_SECS);

    loop {
        let text = strip_ansi(&String::from_utf8_lossy(&raw))
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let lower = text.to_ascii_lowercase();
        if let Some(ssh_err) = detect_ssh_fatal_error(&lower) {
            return Err((ssh_err, format_buffer_tail(&text, 4, 240)));
        }
        if lower.contains("login incorrect") || lower.contains("authentication failed") {
            return Err((
                "Autentikasi perangkat gagal.".to_string(),
                format_buffer_tail(&text, 4, 240),
            ));
        }

        if let Some(last_line) = last_non_empty_line(&text) {
            if is_any_cli_prompt(last_line) {
                return Ok(last_line.to_string());
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(build_initial_prompt_timeout_err(&text));
        }
        let step_wait = if !sent_wake {
            (deadline - now).min(Duration::from_secs(5))
        } else {
            deadline - now
        };
        match conn.read_chunk(step_wait, cancel).await {
            Ok(Some(bytes)) => {
                // Jika perangkat mengirim DSR probe `ESC[6n` (RouterOS tanpa `+t`), balas cepat agar PTY tidak macet.
                if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = conn.write_bytes(b"\x1b[24;1R").await;
                }
                raw.extend_from_slice(&bytes);
                if raw.len() > 128 * 1024 {
                    raw.drain(..64 * 1024);
                }
            }
            Ok(None) => {
                if !sent_wake {
                    sent_wake = true;
                    conn.write_bytes(b"\r")
                        .await
                        .map_err(|e| (e, format_buffer_tail(&text, 4, 240)))?;
                } else {
                    return Err(build_initial_prompt_timeout_err(&text));
                }
            }
            Err(e) => {
                return Err((e, format_buffer_tail(&text, 4, 240)));
            }
        }
    }
}

async fn run_cisco_auto_enable(
    conn: &mut HeadlessConn,
    enable_pw: &Zeroizing<String>,
    cancel: &CancellationToken,
) -> Result<String, String> {
    conn.write_bytes(b"enable\r").await?;

    let mut raw = Vec::new();
    let mut sent_pw = false;
    let deadline = Instant::now() + Duration::from_secs(15);

    loop {
        let text = strip_ansi(&String::from_utf8_lossy(&raw))
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let lower = text.to_ascii_lowercase();

        if lower.contains("% bad secrets")
            || lower.contains("% access denied")
            || lower.contains("% error in authentication")
        {
            return Err("Password Enable Cisco ditolak oleh perangkat.".to_string());
        }

        if !sent_pw {
            if lower.contains("password:") || lower.contains("pass:") {
                let mut payload = enable_pw.as_bytes().to_vec();
                payload.push(b'\r');
                conn.write_bytes(&payload).await?;
                sent_pw = true;
                raw.clear();
                continue;
            }
            // Jika sudah privilege 15 dan `enable` langsung mengembalikan `#` tanpa prompt password
            if text.contains('\n') {
                if let Some(last_line) = last_non_empty_line(&text) {
                    if is_cli_prompt_with_suffix(last_line, '#') {
                        return Ok(last_line.to_string());
                    }
                }
            }
        } else {
            if lower.contains("password:") || lower.contains("pass:") {
                return Err("Password Enable Cisco salah (perangkat meminta Password lagi).".to_string());
            }
            if let Some(last_line) = last_non_empty_line(&text) {
                if is_cli_prompt_with_suffix(last_line, '#') {
                    return Ok(last_line.to_string());
                }
                if is_cli_prompt_with_suffix(last_line, '>') {
                    return Err("Gagal masuk ke mode Privileged-Exec (`#`) setelah mengirim `enable`.".to_string());
                }
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Err("Timeout saat menjalankan Cisco Auto-Enable.".to_string());
        }
        match conn.read_chunk(deadline - now, cancel).await? {
            Some(bytes) => raw.extend_from_slice(&bytes),
            None => return Err("Timeout saat menjalankan Cisco Auto-Enable.".to_string()),
        }
    }
}

fn build_cmd_timeout_err(
    raw: &[u8],
    command: &str,
    timeout_secs: u64,
) -> (String, Option<String>) {
    let raw_norm = strip_ansi(&String::from_utf8_lossy(raw))
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let raw_tail = format_buffer_tail(&raw_norm, 4, 240);
    let partial = clean_cli_output(&String::from_utf8_lossy(raw), command);
    let snippet = if !partial.trim().is_empty() {
        let s = partial
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        if s.is_empty() { raw_tail.clone() } else { Some(s) }
    } else {
        raw_tail.clone()
    };

    let msg = match raw_tail.as_deref() {
        Some(t) => {
            let inline = t.replace('\n', " | ");
            let preview: String = if inline.chars().count() > 120 {
                let mut s: String = inline.chars().take(117).collect();
                s.push_str("...");
                s
            } else {
                inline
            };
            format!("Timeout ({timeout_secs} detik) menunggu akhir output `{command}`. Tail: {preview}")
        }
        None => format!("Timeout ({timeout_secs} detik) menunggu akhir output `{command}`."),
    };
    (msg, snippet)
}

async fn execute_single_command(
    conn: &mut HeadlessConn,
    command: &str,
    expected_prompt: &str,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> Result<(String, usize), (String, Option<String>)> {
    let mut payload = command.as_bytes().to_vec();
    payload.push(b'\r');
    conn.write_bytes(&payload).await.map_err(|e| (e, None))?;

    let mut raw = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);

    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(build_cmd_timeout_err(&raw, command, timeout_secs));
        }

        match conn.read_chunk(deadline - now, cancel).await {
            Ok(Some(bytes)) => {
                if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = conn.write_bytes(b"\x1b[24;1R").await;
                }
                raw.extend_from_slice(&bytes);
                if raw.len() > MAX_RESPONSE_BUF_BYTES {
                    return Err((
                        format!("Output `{command}` melebihi batas 6 MB."),
                        None,
                    ));
                }

                let text = strip_ansi(&String::from_utf8_lossy(&raw))
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");

                // Fail-fast jika `--More--` muncul sebelum selesai
                let lower = text.to_ascii_lowercase();
                if lower.contains("--more--") || lower.contains("---(more") {
                    let tail = format_buffer_tail(&text, 2, 240).unwrap_or_default();
                    return Err((
                        "Output terpotong oleh paging (--More--) meskipun pre-flight sudah dijalankan.".to_string(),
                        Some(tail),
                    ));
                }

                // Prompt penutup hanya boleh dicocokkan setelah melewati baris echo perintah pertama (tahan trailing \r/\n/prompt redraw)
                let lines: Vec<&str> = text.split('\n').collect();
                if let Some(first_content_idx) = lines.iter().position(|l| {
                    let t = l.trim();
                    !t.is_empty() && !is_any_cli_prompt(t)
                }) {
                    let tail_line = lines[first_content_idx + 1..]
                        .iter()
                        .rev()
                        .map(|l| l.trim())
                        .find(|l| !l.is_empty())
                        .unwrap_or("");
                    if !tail_line.is_empty()
                        && (tail_line == expected_prompt
                            || prompt_matches_stem(tail_line, expected_prompt))
                    {
                        let raw_len = raw.len();
                        let cleaned = clean_cli_output(&String::from_utf8_lossy(&raw), command);
                        return Ok((cleaned, raw_len));
                    }
                }
            }
            Ok(None) => {
                return Err(build_cmd_timeout_err(&raw, command, timeout_secs));
            }
            Err(e) => {
                let raw_norm = strip_ansi(&String::from_utf8_lossy(&raw))
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");
                return Err((e, format_buffer_tail(&raw_norm, 4, 240)));
            }
        }
    }
}

fn prompt_matches_stem(candidate: &str, expected: &str) -> bool {
    if !is_any_cli_prompt(candidate) {
        return false;
    }
    let stem_cand = candidate.trim_end_matches(['>', '#', ' ']);
    let stem_exp = expected.trim_end_matches(['>', '#', ' ']);
    !stem_cand.is_empty() && stem_cand == stem_exp
}

// ─── HTTP Client NCM & Auto-Match ─────────────────────────────────────────────

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    if rustls_23::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls_23::crypto::ring::default_provider().install_default();
    }
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(timeout_secs))
        .no_proxy()
        .build()
        .map_err(|e| format!("Gagal menginisialisasi HTTP client: {e}"))
}

pub fn normalize_base_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("URL server NCM belum diisi (buka Settings → NCM Sync).".to_string());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("URL server NCM tidak boleh mengandung spasi.".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    let (scheme, rest_raw) = if let Some(rest) = lower.strip_prefix("https://").map(|_| &trimmed[8..]) {
        ("https", rest)
    } else if let Some(rest) = lower.strip_prefix("http://").map(|_| &trimmed[7..]) {
        ("http", rest)
    } else if trimmed.contains("://") {
        return Err("URL NCM harus menggunakan protokol http:// atau https://.".to_string());
    } else {
        ("http", trimmed)
    };

    // Buang fragment (#...) dan query (?...) bila user menyalin langsung dari URL browser
    let no_frag = rest_raw.split('#').next().unwrap_or(rest_raw);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);

    // Pastikan bagian host (sebelum `/`) tidak kosong
    let host_part = no_query.split('/').next().unwrap_or("");
    if host_part.is_empty() {
        return Err("Alamat host/IP server NCM tidak valid.".to_string());
    }

    let mut normalized = format!("{scheme}://{no_query}").trim_end_matches('/').to_string();
    for suffix in ["/api/devices/summary", "/api/ingest", "/index.html", "/api"] {
        if normalized.to_ascii_lowercase().ends_with(suffix) {
            let keep = normalized.len() - suffix.len();
            normalized.truncate(keep);
            normalized = normalized.trim_end_matches('/').to_string();
        }
    }

    Ok(normalized)
}

pub async fn fetch_ncm_devices(base_url: &str, token: &str) -> Result<NcmDevicesSummaryResponse, String> {
    let url = normalize_base_url(base_url)?;
    let clean_token = token.trim();
    if clean_token.is_empty() {
        return Err("API Token NCM belum tersedia.".to_string());
    }

    let client = build_http_client(15)?;
    let endpoint = format!("{url}/api/devices/summary");
    let resp = client
        .get(&endpoint)
        .bearer_auth(clean_token)
        .send()
        .await
        .map_err(|e| format!("Gagal menghubungi server NCM ({endpoint}): {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(format_http_error(status.as_u16(), &resp.text().await.unwrap_or_default()));
    }

    resp.json::<NcmDevicesSummaryResponse>()
        .await
        .map_err(|e| format!("Respons JSON /api/devices/summary tidak valid: {e}"))
}

pub async fn push_ncm_ingest(
    base_url: &str,
    token: &str,
    device_id: &str,
    payload: &NcmIngestRequest,
) -> Result<NcmIngestResponse, String> {
    let url = normalize_base_url(base_url)?;
    let clean_token = token.trim();
    if clean_token.is_empty() {
        return Err("API Token NCM belum tersimpan di OS Keyring.".to_string());
    }

    let client = build_http_client(30)?;
    let endpoint = format!("{url}/api/ingest/{device_id}");
    let resp = client
        .post(&endpoint)
        .bearer_auth(clean_token)
        .json(payload)
        .send()
        .await
        .map_err(|e| format!("Gagal mengunggah data ke NCM ({endpoint}): {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        let body_text = resp.text().await.unwrap_or_default();
        return Err(format_http_error(status.as_u16(), &body_text));
    }

    resp.json::<NcmIngestResponse>()
        .await
        .map_err(|e| format!("Respons JSON /api/ingest tidak valid: {e}"))
}

fn format_http_error(status: u16, body: &str) -> String {
    let parsed: Option<NcmServerErrorBody> = serde_json::from_str(body).ok();
    match status {
        401 => "HTTP 401 Unauthorized: API Token NCM tidak valid atau sudah dicabut. Perbarui token di Settings → NCM Sync.".to_string(),
        403 => "HTTP 403 Forbidden: Token NCM hanya memiliki scope `read`. Buat token baru dengan scope `Read + Ingest` di halaman Token API NCM.".to_string(),
        404 => "HTTP 404 Not Found: Perangkat target (`ncm_device_id`) tidak ditemukan di NCM. Jalankan Auto-Match ulang.".to_string(),
        413 => "HTTP 413 Payload Too Large: Ukuran output melebihi batas 5 MB server NCM.".to_string(),
        422 => {
            if let Some(p) = parsed {
                let f = p.field.as_deref().unwrap_or("-");
                let s = p.snippet.as_deref().unwrap_or("");
                let code_tag = if p.code.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", p.code)
                };
                if s.is_empty() {
                    format!("HTTP 422{code_tag} Validasi NCM gagal pada field `{f}`: {}", p.error)
                } else {
                    format!("HTTP 422{code_tag} Validasi NCM gagal pada field `{f}`: {} ({s})", p.error)
                }
            } else {
                format!("HTTP 422 Validasi NCM gagal: {body}")
            }
        }
        _ => {
            if let Some(p) = parsed.filter(|x| !x.error.is_empty()) {
                format!("HTTP {status}: {}", p.error)
            } else if body.trim().is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {}", body.trim())
            }
        }
    }
}

/// Cocokkan `profile.host` terhadap `device.ips` (fallback `device.mgmt`) tanpa memodifikasi DB.
pub fn compute_auto_match(
    profiles: &[Profile],
    devices: &[NcmDeviceSummary],
) -> Vec<NcmAutoMatchItem> {
    let mut ip_index: HashMap<String, Vec<&NcmDeviceSummary>> = HashMap::new();
    for dev in devices {
        if !dev.ips.is_empty() {
            for ip in &dev.ips {
                let clean = ip.trim().to_string();
                if !clean.is_empty() {
                    ip_index.entry(clean).or_default().push(dev);
                }
            }
        } else if !dev.mgmt.trim().is_empty() {
            ip_index.entry(dev.mgmt.trim().to_string()).or_default().push(dev);
        }
    }

    profiles
        .iter()
        .map(|p| {
            let host = p.host.trim().to_string();
            let supported = p.protocol == "ssh" || p.protocol == "telnet";
            if !supported || host.is_empty() {
                return NcmAutoMatchItem {
                    profile_id: p.id.clone(),
                    profile_name: p.name.clone(),
                    group_path: p.group_path.clone(),
                    host,
                    protocol: p.protocol.clone(),
                    status: "unsupported".to_string(),
                    current_device_id: p.ncm_device_id.clone(),
                    current_sync_enabled: p.ncm_sync_enabled,
                    matched_device_id: None,
                    matched_device_label: None,
                    matched_device_vendor: None,
                    matched_device_site: None,
                    candidate_count: 0,
                };
            }

            if let Some(cands) = ip_index.get(&host) {
                if cands.len() == 1 {
                    let dev = cands[0];
                    return NcmAutoMatchItem {
                        profile_id: p.id.clone(),
                        profile_name: p.name.clone(),
                        group_path: p.group_path.clone(),
                        host,
                        protocol: p.protocol.clone(),
                        status: "matched".to_string(),
                        current_device_id: p.ncm_device_id.clone(),
                        current_sync_enabled: p.ncm_sync_enabled,
                        matched_device_id: Some(dev.id.clone()),
                        matched_device_label: Some(dev.label.clone()),
                        matched_device_vendor: Some(dev.vendor.clone()),
                        matched_device_site: Some(dev.site.clone()),
                        candidate_count: 1,
                    };
                }
                return NcmAutoMatchItem {
                    profile_id: p.id.clone(),
                    profile_name: p.name.clone(),
                    group_path: p.group_path.clone(),
                    host,
                    protocol: p.protocol.clone(),
                    status: "ambiguous".to_string(),
                    current_device_id: p.ncm_device_id.clone(),
                    current_sync_enabled: p.ncm_sync_enabled,
                    matched_device_id: None,
                    matched_device_label: None,
                    matched_device_vendor: None,
                    matched_device_site: None,
                    candidate_count: cands.len(),
                };
            }

            NcmAutoMatchItem {
                profile_id: p.id.clone(),
                profile_name: p.name.clone(),
                group_path: p.group_path.clone(),
                host,
                protocol: p.protocol.clone(),
                status: "unmatched".to_string(),
                current_device_id: p.ncm_device_id.clone(),
                current_sync_enabled: p.ncm_sync_enabled,
                matched_device_id: None,
                matched_device_label: None,
                matched_device_vendor: None,
                matched_device_site: None,
                candidate_count: 0,
            }
        })
        .collect()
}

// ─── Helper Timestamp ISO-8601 UTC Pure-Rust ──────────────────────────────────

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_iso8601_utc() -> String {
    format_unix_ms_iso8601(now_epoch_ms() as u64)
}

fn format_unix_ms_iso8601(ms_since_epoch: u64) -> String {
    let total_secs = (ms_since_epoch / 1000) as i64;
    let millis = (ms_since_epoch % 1000) as u32;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);

    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Algoritma Howard Hinnant (civil_from_days) untuk konversi epoch days -> YYYY-MM-DD
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

// ─── Unit Tests (T5) ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_profile(id: &str, name: &str, group: &str, proto: &str, host: &str) -> Profile {
        Profile {
            id: id.to_string(),
            name: name.to_string(),
            group_path: group.to_string(),
            protocol: proto.to_string(),
            host: host.to_string(),
            port: if proto == "telnet" { 23 } else { 22 },
            username: "diki".to_string(),
            auth_method: "password".to_string(),
            key_path: String::new(),
            has_password: true,
            has_enable_password: true,
            serial_port: String::new(),
            baud_rate: 9600,
            data_bits: 8,
            parity: "none".to_string(),
            stop_bits: 1,
            ftps: false,
            ftps_insecure: false,
            legacy_mode: true,
            device_vendor: Some("cisco_ios_switch".to_string()),
            enable_logging: false,
            ncm_device_id: None,
            ncm_sync_enabled: false,
            ncm_last_sync_at: None,
            ncm_last_status: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn test_validate_readonly_command() {
        // Whitelist lolos
        for ok in [
            "terminal length 0",
            "set cli screen-length 0",
            "show running-config",
            "show interfaces status",
            "show cdp neighbors detail",
            "show mac address-table",
            "show ip arp",
            "show configuration | no-more",
            "show arp no-resolve | no-more",
            "/export terse",
            "/interface print detail without-paging",
            "/ip neighbor print detail without-paging",
            "/interface bridge host print without-paging",
            "/ip arp print without-paging",
        ] {
            assert!(validate_readonly_command(ok).is_ok(), "Harusnya lolos: {ok}");
        }

        // Blacklist / berbahaya ditolak mutlak
        for bad in [
            "",
            "configure terminal",
            "conf t",
            "write memory",
            "wr",
            "reload",
            "erase startup-config",
            "delete flash:vlan.dat",
            "copy running-config tftp:",
            "shutdown",
            "no shutdown",
            "set hostname hacked",
            "show running-config; reload",
            "show version && write",
            "show running-config\nconfigure terminal",
            "show version > flash:out.txt",
            "show running-config | redirect tftp://1.2.3.4/cfg",
            "ping 8.8.8.8",
            "debug ip packet",
        ] {
            assert!(validate_readonly_command(bad).is_err(), "Harusnya ditolak: {bad}");
        }
    }

    #[test]
    fn test_clean_cli_output() {
        let raw = "\x1b[1;32mSWACC3#\x1b[0mshow ip arp\r\nProtocol  Address          Age (min)  Hardware Addr   Type   Interface\r\nInternet  10.10.10.1              -   0011.2233.4455  ARPA   Vlan10\r\nSWACC3# ";
        let cleaned = clean_cli_output(raw, "show ip arp");
        assert_eq!(
            cleaned,
            "Protocol  Address          Age (min)  Hardware Addr   Type   Interface\nInternet  10.10.10.1              -   0011.2233.4455  ARPA   Vlan10"
        );
    }

    #[test]
    fn test_detect_cli_error() {
        assert!(detect_cli_error("% Invalid input detected at '^' marker.").is_some());
        assert!(detect_cli_error("% Ambiguous command: \"sh mac\"").is_some());
        assert!(detect_cli_error("% Incomplete command.").is_some());
        assert!(detect_cli_error("% Authorization failed.").is_some());
        assert!(detect_cli_error("% LLDP is not enabled").is_some());
        assert!(detect_cli_error("bad command name foo").is_some());
        assert!(detect_cli_error("syntax error (line 1 column 5)").is_some());
        assert!(detect_cli_error("line 1\n --More-- \nline 2").is_some());
        assert!(detect_cli_error("Building configuration...\n!\nhostname SWACC3\nend").is_none());
    }

    #[tokio::test]
    async fn test_fail_fast_mock_runner() {
        let mock = MockTransport {
            sent_commands: Vec::new(),
            responses: vec![
                "\r\nSWACC3>".to_string(),
                "enable\r\nPassword: ".to_string(),
                "\r\nSWACC3#".to_string(),
                "terminal length 0\r\nSWACC3#".to_string(),
                "show running-config\r\nBuilding configuration...\n!\nhostname SWACC3\nend\r\nSWACC3#".to_string(),
                "show interfaces status\r\n% Invalid input detected at '^' marker.\r\nSWACC3#".to_string(),
                // Command ke-3..5 di bawah ini TIDAK BOLEH pernah dikirim saat strict=true!
                "show cdp neighbors detail\r\nSWACC3#".to_string(),
            ],
            cursor: 0,
            closed: false,
        };

        let plan = build_command_plan(
            Some("cisco_ios_switch"),
            &[
                "config".to_string(),
                "status".to_string(),
                "neighbors".to_string(),
                "mac".to_string(),
                "arp".to_string(),
            ],
        )
        .unwrap();

        let epw = Zeroizing::new("enable123".to_string());
        let cancel = CancellationToken::new();
        let mut events = Vec::new();
        let res = collect_device_outputs_with_conn(
            HeadlessConn::Mock(mock),
            Vec::new(),
            "ciscoios",
            &plan,
            Some(&epw),
            true,
            "p-swacc3",
            &cancel,
            |ev| events.push(ev),
        )
        .await;

        let err = match res {
            Ok(_) => panic!("Harusnya berhenti dengan error pada Strict Mode"),
            Err(e) => e,
        };
        assert_eq!(err.1.as_deref(), Some("status"));
        assert!(err.0.contains("Invalid input detected"));
        // Pastikan event RunningCommand hanya sampai index 2 (config + status), tidak ke-3 (neighbors)
        let run_count = events
            .iter()
            .filter(|e| matches!(e, SyncProgressEvent::RunningCommand { .. }))
            .count();
        assert_eq!(run_count, 2);
        assert!(events.iter().any(|e| matches!(e, SyncProgressEvent::Aborted { .. })));
    }

    #[tokio::test]
    async fn test_non_strict_optional_warning_vs_critical_stop() {
        // Non-strict: error pada `neighbors` dilewati sebagai warning, tapi `config` tetap terisi
        let mock = MockTransport {
            sent_commands: Vec::new(),
            responses: vec![
                "\r\nSWACC3#".to_string(),
                "enable\r\nPassword: ".to_string(),
                "\r\nSWACC3#".to_string(),
                "terminal length 0\r\nSWACC3#".to_string(),
                "show running-config\r\n!\nhostname SWACC3\nend\r\nSWACC3#".to_string(),
                "show cdp neighbors detail\r\n% CDP is not enabled\r\nSWACC3#".to_string(),
                "show ip arp\r\nInternet 10.10.10.1 - 0011.2233.4455 ARPA Vlan1\r\nSWACC3#".to_string(),
            ],
            cursor: 0,
            closed: false,
        };

        let plan = build_command_plan(
            Some("cisco_ios_switch"),
            &["config".to_string(), "neighbors".to_string(), "arp".to_string()],
        )
        .unwrap();
        let epw = Zeroizing::new("enable123".to_string());
        let cancel = CancellationToken::new();

        let collected = collect_device_outputs_with_conn(
            HeadlessConn::Mock(mock),
            Vec::new(),
            "ciscoios",
            &plan,
            Some(&epw),
            false,
            "p-swacc3",
            &cancel,
            |_| {},
        )
        .await
        .expect("Non-strict harus tetap sukses ketika hanya command opsional error");

        assert!(collected.payloads.contains_key("config"));
        assert!(!collected.payloads.contains_key("neighbors"));
        assert!(collected.payloads.contains_key("arp"));
        assert_eq!(collected.warnings.len(), 1);
    }

    #[tokio::test]
    async fn test_privilege_level_5_enable_flow() {
        // Cisco 7606 akun priv level 5 sudah memakai prompt `#` saat login pertama
        let mock = MockTransport {
            sent_commands: Vec::new(),
            responses: vec![
                "\r\nRouter-Megaxus-IDC3D#".to_string(),
                "enable\r\nPassword: ".to_string(),
                "\r\nRouter-Megaxus-IDC3D#".to_string(),
                "terminal length 0\r\nRouter-Megaxus-IDC3D#".to_string(),
                "show ip arp\r\nProtocol Address Age Hardware Addr Type Interface\r\nRouter-Megaxus-IDC3D#".to_string(),
            ],
            cursor: 0,
            closed: false,
        };
        let plan = build_command_plan(Some("cisco_ios_router"), &["arp".to_string()]).unwrap();
        let epw = Zeroizing::new("priv15pass".to_string());
        let cancel = CancellationToken::new();

        let collected = collect_device_outputs_with_conn(
            HeadlessConn::Mock(mock),
            Vec::new(),
            "ciscoios",
            &plan,
            Some(&epw),
            true,
            "p-rtr",
            &cancel,
            |_| {},
        )
        .await
        .expect("Cisco priv-5 harus tetap menjalankan enable + password");

        assert!(collected.payloads.contains_key("arp"));
    }

    #[test]
    fn test_auto_match_profiles() {
        let profiles = vec![
            sample_profile("p1", "ROUTER-7606-MAIN-IDC", "IDC", "ssh", "122.102.48.1"),
            sample_profile("p2", "SW ACC3 IDC", "IDC", "ssh", "10.10.10.19"),
            sample_profile("p3", "SW LT 5", "Office Megaxus", "telnet", "10.30.30.3"),
            sample_profile("p4", "Switch IT Room", "Office Megaxus", "ssh", "10.0.0.252"),
            sample_profile("p5", "Console Switch", "Lab", "serial", ""),
        ];

        let devices = vec![
            NcmDeviceSummary {
                id: "dev-rtr1".to_string(),
                label: "ROUTER-7606-MAIN".to_string(),
                vendor: "ciscoios".to_string(),
                devtype: "router".to_string(),
                status: "active".to_string(),
                site: "IDC".to_string(),
                mgmt: "122.102.48.1".to_string(),
                mgmt_all: String::new(),
                ips: vec!["122.102.48.1".to_string()],
                last_config_at: None,
                neighbors_fetched_at: None,
                mac_fetched_at: None,
                arp_fetched_at: None,
            },
            NcmDeviceSummary {
                id: "dev-sw3".to_string(),
                label: "SWACC3".to_string(),
                vendor: "ciscoios".to_string(),
                devtype: "switch".to_string(),
                status: "active".to_string(),
                site: "IDC".to_string(),
                mgmt: "10.10.10.19".to_string(),
                mgmt_all: String::new(),
                ips: vec!["10.10.10.19".to_string()],
                last_config_at: None,
                neighbors_fetched_at: None,
                mac_fetched_at: None,
                arp_fetched_at: None,
            },
        ];

        let matched = compute_auto_match(&profiles, &devices);
        assert_eq!(matched[0].status, "matched");
        assert_eq!(matched[0].matched_device_id.as_deref(), Some("dev-rtr1"));
        assert_eq!(matched[1].status, "matched");
        assert_eq!(matched[1].matched_device_id.as_deref(), Some("dev-sw3"));
        assert_eq!(matched[2].status, "unmatched");
        assert_eq!(matched[3].status, "unmatched");
        assert_eq!(matched[4].status, "unsupported");
    }

    #[test]
    fn test_format_unix_ms_iso8601() {
        assert_eq!(format_unix_ms_iso8601(0), "1970-01-01T00:00:00.000Z");
        // 2026-11-23T10:30:00.123Z -> epoch ms check
        let s = format_unix_ms_iso8601(1_795_429_800_123);
        assert!(s.ends_with(".123Z"));
        assert_eq!(s.len(), 24);
    }

    #[test]
    fn test_normalize_base_url() {
        assert_eq!(
            normalize_base_url("172.16.0.248:8765").unwrap(),
            "http://172.16.0.248:8765"
        );
        assert_eq!(
            normalize_base_url("localhost:8765/").unwrap(),
            "http://localhost:8765"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:8765/#devices").unwrap(),
            "http://127.0.0.1:8765"
        );
        assert_eq!(
            normalize_base_url("http://172.16.0.248:8765/index.html?x=1").unwrap(),
            "http://172.16.0.248:8765"
        );
        assert_eq!(
            normalize_base_url("https://ncm.local:8443/api/devices/summary").unwrap(),
            "https://ncm.local:8443"
        );
        assert!(normalize_base_url("   ").is_err());
        assert!(normalize_base_url("http://localhost:8765 bad").is_err());
        assert!(normalize_base_url("ftp://172.16.0.248:8765").is_err());
    }

    #[test]
    fn test_build_http_client() {
        assert!(build_http_client(5).is_ok());
    }

    #[tokio::test]
    async fn test_fetch_ncm_devices_http() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let (status, body) = if req_str.contains("authorization: bearer nad_test123") {
                    (
                        "200 OK",
                        r#"{"success":true,"version":305,"count":1,"devices":[{"id":"dev-sw3","label":"SWACC3","vendor":"ciscoios","devtype":"switch","status":"active","site":"IDC","mgmt":"10.10.10.19","mgmt_all":"","ips":["10.10.10.19"],"lastConfigAt":null,"neighborsFetchedAt":null,"macFetchedAt":null,"arpFetchedAt":null}]}"#,
                    )
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"error":"Token tidak valid","code":"UNAUTHORIZED"}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let ok_res = fetch_ncm_devices(&format!("127.0.0.1:{port}"), "nad_test123")
            .await
            .expect("HTTP 200 GET /api/devices/summary harus berhasil");
        assert!(ok_res.success);
        assert_eq!(ok_res.count, 1);
        assert_eq!(ok_res.devices[0].label, "SWACC3");

        let err_res = fetch_ncm_devices(&format!("http://127.0.0.1:{port}"), "nad_wrong")
            .await
            .expect_err("HTTP 401 harus mengembalikan pesan error yang jelas");
        assert!(err_res.contains("401"));

        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_mikrotik_ros6_ansi_banner_and_trailing_crlf_sync() {
        let banner_and_prompt = concat!(
            "\r\n  MMM      MMM       KKK                          TTTTTTTTTTT      KKK\r\n",
            "  MikroTik RouterOS 6.48.6 (c) 1999-2021       http://www.mikrotik.com/\r\n",
            "  model = CRS309-1G-8S+\r\n\r\n",
            "\x1b[1;36m[Diki@SW.Storage1.Main]\x1b[0m > \r\x1b[K"
        )
        .to_string();

        let export_terse_resp = concat!(
            "\r\x1b[1;36m[Diki@SW.Storage1.Main]\x1b[0m > \r\n",
            "\x1b[1;36m[Diki@SW.Storage1.Main]\x1b[0m > /export terse\r\n",
            "# dec/07/2026 11:44:00 by RouterOS 6.48.6\r\n",
            "# model = CRS309-1G-8S+\r\n",
            "/interface bridge add name=bridge1\r\n",
            "/system identity set name=SW.Storage1.Main\r\n",
            "\x1b[1;36m[Diki@SW.Storage1.Main]\x1b[0m > \r\n\r\x1b[K"
        )
        .to_string();

        let mock = MockTransport {
            sent_commands: Vec::new(),
            responses: vec![banner_and_prompt, export_terse_resp],
            cursor: 0,
            closed: false,
        };

        let plan = build_command_plan(Some("mikrotik6"), &["config".to_string()]).unwrap();
        assert_eq!(plan.ncm_vendor, "mikrotik6");
        assert!(plan.preflight.is_none());

        let cancel = CancellationToken::new();
        let collected = collect_device_outputs_with_conn(
            HeadlessConn::Mock(mock),
            Vec::new(),
            &plan.ncm_vendor,
            &plan,
            None,
            true,
            "p-mt-crs309",
            &cancel,
            |_| {},
        )
        .await
        .expect("Sync MikroTik RouterOS 6.48.6 dengan ANSI & trailing CR/LF harus sukses");

        assert_eq!(collected.ncm_vendor, "mikrotik6");
        assert_eq!(collected.commands_run, vec!["/export terse".to_string()]);
        let cfg = collected
            .payloads
            .get("config")
            .expect("payload config harus terisi");
        assert!(!cfg.contains("\x1b"));
        assert!(!cfg.contains("[Diki@SW.Storage1.Main]"));
        assert_eq!(
            cfg,
            "# dec/07/2026 11:44:00 by RouterOS 6.48.6\n# model = CRS309-1G-8S+\n/interface bridge add name=bridge1\n/system identity set name=SW.Storage1.Main"
        );
    }

    #[tokio::test]
    async fn test_wait_for_initial_prompt_timeout_includes_tail() {
        let mut conn = HeadlessConn::Mock(MockTransport {
            sent_commands: Vec::new(),
            responses: vec![
                "\r\nMikroTik RouterOS 6.48.6\r\nStarting console...\r\n\x1b[6n\r\n".to_string(),
            ],
            cursor: 0,
            closed: false,
        });
        let cancel = CancellationToken::new();

        let err = wait_for_initial_prompt(&mut conn, Vec::new(), &cancel)
            .await
            .expect_err("Harusnya timeout jika tidak ada prompt CLI valid");

        assert!(err.0.contains("Timeout menunggu CLI prompt awal"));
        assert!(err.0.contains("Starting console..."));
        let tail = err.1.expect("Snippet tail buffer harus disertakan");
        assert!(tail.contains("MikroTik RouterOS 6.48.6"));
        assert!(tail.contains("Starting console..."));
    }

    #[test]
    fn test_effective_headless_ssh_username_mikrotik() {
        for v in ["mikrotik", "mikrotik6", "mikrotik7", "mikrotik_v6", "mikrotik_v7"] {
            assert_eq!(effective_headless_ssh_username("Diki", v), "Diki+ct200w");
            assert_eq!(effective_headless_ssh_username("Diki+ct200w", v), "Diki+ct200w");
            assert_eq!(effective_headless_ssh_username("Diki+ct", v), "Diki+ct");
        }
        for v in ["ciscoios", "cisconxos", "juniper", "juniper_ex", "auto"] {
            assert_eq!(effective_headless_ssh_username("Diki", v), "Diki");
        }
    }

    #[test]
    fn test_resolve_ncm_vendor_and_command_plan_canonical_slugs() {
        let cases = [
            ("mikrotik6", "mikrotik6", None, "/export terse"),
            ("mikrotik_v6", "mikrotik6", None, "/export terse"),
            ("mikrotik7", "mikrotik7", None, "/export terse"),
            ("mikrotik_v7", "mikrotik7", None, "/export terse"),
            ("mikrotik", "mikrotik7", None, "/export terse"),
            ("cisconxos", "cisconxos", Some("terminal length 0"), "show running-config"),
            ("cisco_nxos", "cisconxos", Some("terminal length 0"), "show running-config"),
            ("juniper_ex", "juniper_ex", Some("set cli screen-length 0"), "show configuration | no-more"),
            ("juniper", "juniper", Some("set cli screen-length 0"), "show configuration | no-more"),
            ("juniper_junos", "juniper", Some("set cli screen-length 0"), "show configuration | no-more"),
            ("ciscoios", "ciscoios", Some("terminal length 0"), "show running-config"),
            ("auto", "ciscoios", Some("terminal length 0"), "show running-config"),
        ];

        for (input, expected_slug, expected_pre, expected_cfg_cmd) in cases {
            assert_eq!(resolve_ncm_vendor(Some(input)), expected_slug);
            let plan = build_command_plan(Some(input), &["config".to_string()]).unwrap();
            assert_eq!(plan.ncm_vendor, expected_slug);
            assert_eq!(plan.preflight.as_deref(), expected_pre);
            assert_eq!(plan.steps[0].command, expected_cfg_cmd);
        }

        // Test resolusi vendor efektif saat profil lokal masih "auto" / generik
        assert_eq!(select_effective_vendor(Some("auto"), Some("mikrotik6")), Some("mikrotik6"));
        assert_eq!(select_effective_vendor(None, Some("juniper_ex")), Some("juniper_ex"));
        assert_eq!(select_effective_vendor(Some("mikrotik"), Some("mikrotik6")), Some("mikrotik6"));
        assert_eq!(select_effective_vendor(Some("juniper_junos"), Some("juniper_ex")), Some("juniper_ex"));
        assert_eq!(select_effective_vendor(Some("cisco_nxos"), Some("ciscoios")), Some("cisco_nxos"));
    }
}
