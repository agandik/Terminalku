//! Manajemen sesi remote. Fase 0 hanya berisi loopback (echo lokal);
//! implementasi SSH/Telnet/Serial/FTP ditambahkan di fase berikutnya.

pub mod loopback;
pub mod local_pty;
pub mod output_processor;
pub mod ssh;
pub mod ssh_compat;
pub mod telnet;
pub mod serial;
pub mod ftp;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::ipc::Channel;

/// Identitas unik tiap sesi (tab).
pub type SessionId = u32;

/// Potongan byte output dari sebuah sesi menuju UI.
/// Byte dikirim dalam base64 setelah diproses di Rust (CLI highlight & passive vendor detection).
#[derive(Clone, Serialize)]
pub struct SessionOutput {
    pub session_id: SessionId,
    /// Byte output, di-encode base64 agar aman lewat IPC JSON.
    pub data_b64: String,
    /// Hasil deteksi pasif vendor/OS perangkat dari stream output (dikirim saat baru terdeteksi).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_vendor: Option<String>,
}

/// Kontrak umum semua jenis sesi. Semua fase protokol mengimplementasikan ini.
pub trait Session: Send {
    /// Tulis byte input (keystroke) dari UI ke koneksi.
    fn write(&mut self, data: &[u8]) -> Result<(), String>;
    /// Beri tahu koneksi ukuran terminal baru (SSH window_change, Telnet NAWS, dst).
    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String>;
    /// Tutup koneksi & bebaskan resource.
    fn close(&mut self) -> Result<(), String>;
    /// Reset deteksi vendor pasif agar stream membaca ulang banner/prompt sesi.
    fn reset_vendor_detection(&mut self) {}
    /// Memungkinkan downcasting dari dyn Session ke tipe konkrit.
    #[allow(dead_code)]
    fn as_any(&self) -> &dyn std::any::Any;
    /// Memungkinkan downcasting mutabel dari dyn Session ke tipe konkrit.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

/// Menyimpan semua sesi aktif. Dibungkus Mutex agar aman dipakai lintas command.
pub struct SessionManager {
    inner: Mutex<Inner>,
    cli_highlight_enabled: Arc<AtomicBool>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            cli_highlight_enabled: Arc::new(AtomicBool::new(true)),
        }
    }
}

#[derive(Default)]
struct Inner {
    next_id: SessionId,
    sessions: HashMap<SessionId, Box<dyn Session>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Daftarkan sesi baru (sinkron), kembalikan id-nya.
    pub fn insert(&self, make: impl FnOnce(SessionId) -> Box<dyn Session>) -> SessionId {
        let mut inner = self.lock_inner();
        let id = inner.next_id;
        inner.next_id += 1;
        let session = make(id);
        inner.sessions.insert(id, session);
        id
    }

    /// Ambil id baru tanpa langsung menyisipkan sesi. Dipakai bila pembuatan
    /// sesi bersifat async (mis. SSH) dan id dibutuhkan lebih dulu untuk Channel.
    pub fn reserve_id(&self) -> SessionId {
        let mut inner = self.lock_inner();
        let id = inner.next_id;
        inner.next_id += 1;
        id
    }

    /// Sisipkan sesi yang sudah jadi dengan id hasil `reserve_id`.
    pub fn insert_ready(&self, id: SessionId, session: Box<dyn Session>) {
        let mut inner = self.lock_inner();
        inner.sessions.insert(id, session);
    }

    pub fn write(&self, id: SessionId, data: &[u8]) -> Result<(), String> {
        let mut inner = self.lock_inner();
        inner
            .sessions
            .get_mut(&id)
            .ok_or_else(|| format!("sesi {id} tidak ditemukan"))?
            .write(data)
    }

    pub fn resize(&self, id: SessionId, cols: u16, rows: u16) -> Result<(), String> {
        let mut inner = self.lock_inner();
        inner
            .sessions
            .get_mut(&id)
            .ok_or_else(|| format!("sesi {id} tidak ditemukan"))?
            .resize(cols, rows)
    }

    pub fn close(&self, id: SessionId) -> Result<(), String> {
        let mut inner = self.lock_inner();
        if let Some(mut session) = inner.sessions.remove(&id) {
            session.close()?;
        }
        Ok(())
    }

    /// Ambil flag global CLI highlighting untuk sesi baru/berjalan.
    pub fn cli_highlight_flag(&self) -> Arc<AtomicBool> {
        self.cli_highlight_enabled.clone()
    }

    /// Ubah status pewamaan Network CLI di seluruh sesi aktif secara live.
    pub fn set_cli_highlight(&self, enabled: bool) {
        self.cli_highlight_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Minta sesi tertentu mengulang deteksi pasif vendor/OS.
    pub fn reset_vendor_detection(&self, id: SessionId) -> Result<(), String> {
        let mut inner = self.lock_inner();
        let session = inner
            .sessions
            .get_mut(&id)
            .ok_or_else(|| format!("sesi {id} tidak ditemukan"))?;
        session.reset_vendor_detection();
        Ok(())
    }

    /// Eksekusi operasi mutabel pada sesi tertentu dengan meminjam sesi secara aman.
    pub fn with_session_mut<R>(&self, id: SessionId, f: impl FnOnce(&mut dyn Session) -> Result<R, String>) -> Result<R, String> {
        let mut inner = self.lock_inner();
        let session = inner.sessions.get_mut(&id)
            .ok_or_else(|| format!("Sesi {id} tidak ditemukan"))?;
        f(session.as_mut())
    }
}

/// Channel output milik satu sesi (dipegang implementasi Session untuk push data ke UI).
pub type OutputChannel = Channel<SessionOutput>;

// ─── Cisco Auto-Enable State Machine (Fase 18, D-36) ──────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AutoEnableState {
    WaitingUserExecPrompt,
    WaitingPasswordPrompt,
    Done,
}

/// State machine untuk mengotomatisasi perintah `enable` + pengiriman password
/// enable pada perangkat jaringan (Cisco IOS/IOS-XE/Catalyst/NX-OS, dll).
/// Dibungkus `zeroize::Zeroizing` agar password enable di memori dibersihkan saat selesai.
pub struct AutoEnableTracker {
    enable_password: Option<zeroize::Zeroizing<String>>,
    state: AutoEnableState,
    buf: String,
}

impl AutoEnableTracker {
    pub fn new(enable_password: Option<String>) -> Self {
        let clean = enable_password.filter(|s| !s.is_empty()).map(zeroize::Zeroizing::new);
        let state = if clean.is_some() {
            AutoEnableState::WaitingUserExecPrompt
        } else {
            AutoEnableState::Done
        };
        Self {
            enable_password: clean,
            state,
            buf: String::new(),
        }
    }

    /// Evaluasi potongan byte output baru dari perangkat.
    /// Mengembalikan `Some(bytes_to_send)` bila perlu mengirim `enable\r` atau `<enable_password>\r`.
    pub fn feed(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        if self.state == AutoEnableState::Done {
            return None;
        }
        let text = String::from_utf8_lossy(data);
        self.buf.push_str(&text);
        if self.buf.len() > 2048 {
            let drain_to = self.buf.len() - 1024;
            // Pastikan batas karakter UTF-8 aman
            let safe_idx = self.buf.char_indices().map(|(i, _)| i).find(|&i| i >= drain_to).unwrap_or(0);
            self.buf.drain(..safe_idx);
        }

        let last_line = self
            .buf
            .rsplit(['\r', '\n'])
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("");

        match self.state {
            AutoEnableState::WaitingUserExecPrompt => {
                // Jika terdeteksi prompt CLI awal — baik `>` (privilege 1) maupun `#`
                // (privilege 2..14 pada Cisco IOS seperti privilege level 5 yang tetap
                // menampilkan `#` namun masih butuh `enable` untuk naik ke privilege 15) —
                // kirim `enable\r`.
                if is_cli_prompt_with_suffix(last_line, '>')
                    || is_cli_prompt_with_suffix(last_line, '#')
                {
                    self.state = AutoEnableState::WaitingPasswordPrompt;
                    self.buf.clear();
                    return Some(b"enable\r".to_vec());
                }
                None
            }
            AutoEnableState::WaitingPasswordPrompt => {
                let lower = self.buf.to_lowercase();
                if lower.contains("password:") || lower.contains("pass:") {
                    self.state = AutoEnableState::Done;
                    self.buf.clear();
                    if let Some(pw) = self.enable_password.take() {
                        let mut payload = pw.as_bytes().to_vec();
                        payload.push(b'\r');
                        return Some(payload);
                    }
                    return None;
                }
                // Jika setelah echo `enable` perangkat langsung kembali ke `#` tanpa minta password
                if lower.contains("enable") && is_cli_prompt_with_suffix(last_line, '#') {
                    self.state = AutoEnableState::Done;
                    self.enable_password = None;
                    self.buf.clear();
                }
                None
            }
            AutoEnableState::Done => None,
        }
    }
}

/// Cek apakah sebuah baris merupakan CLI prompt perangkat jaringan yang diakhiri `suffix` (`>` atau `#`),
/// misalnya `Router>`, `Cisco-7606>`, `SW_CORE_01#`, `RP/0/RSP0/CPU0:Router>`.
pub(crate) fn is_cli_prompt_with_suffix(line: &str, suffix: char) -> bool {
    let trimmed = line.trim();
    if !trimmed.ends_with(suffix) {
        return false;
    }
    let host_part = &trimmed[..trimmed.len() - suffix.len_utf8()];
    if host_part.is_empty() || host_part.len() > 64 {
        return false;
    }
    // Hostname prompt CLI tidak mengandung spasi dan tidak diawali `<` (tag/banner)
    if host_part.starts_with('<') || host_part.contains(char::is_whitespace) {
        return false;
    }
    // Wajib memiliki minimal 1 karakter alfanumerik dan seluruh karakternya valid untuk hostname/prompt
    let has_alnum = host_part.chars().any(|c| c.is_ascii_alphanumeric());
    let all_valid = host_part.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '(' | ')')
    });
    has_alnum && all_valid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auto_enable_tracker_flow() {
        let mut tracker = AutoEnableTracker::new(Some("secret123".to_string()));

        // Banner dengan tanda `--->` tidak boleh memicu enable
        assert_eq!(tracker.feed(b"Welcome to Cisco 7606 --->\r\n"), None);

        // Prompt user-exec `Router-7606>` memicu `enable\r`
        assert_eq!(
            tracker.feed(b"\r\nRouter-7606> "),
            Some(b"enable\r".to_vec())
        );

        // Prompt `Password: ` memicu pengiriman enable password
        assert_eq!(
            tracker.feed(b"enable\r\nPassword: "),
            Some(b"secret123\r".to_vec())
        );

        // Setelah selesai, prompt berikutnya tidak memicu apa pun lagi
        assert_eq!(tracker.feed(b"\r\nRouter-7606# "), None);
        assert_eq!(tracker.feed(b"\r\nRouter-7606> "), None);

        // Kasus Cisco privilege level 5: prompt awal sudah `#` (`Router-Megaxus-IDC3D#`),
        // namun tetap harus mengirim `enable\r` lalu `<enable_password>\r` untuk naik ke privilege 15.
        let mut tracker_priv5 = AutoEnableTracker::new(Some("enablepass".to_string()));
        assert_eq!(
            tracker_priv5.feed(b"\r\nRouter-Megaxus-IDC3D#"),
            Some(b"enable\r".to_vec())
        );
        assert_eq!(
            tracker_priv5.feed(b"enable\r\nPassword: "),
            Some(b"enablepass\r".to_vec())
        );
        assert_eq!(tracker_priv5.feed(b"\r\nRouter-Megaxus-IDC3D#"), None);
    }
}
