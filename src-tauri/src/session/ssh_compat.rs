//! Sesi SSH via binary `ssh` sistem — untuk perangkat legacy yang hanya mendukung
//! algoritma lama (mis. diffie-hellman-group1-sha1, ssh-rsa).
//!
//! Alih-alih mengimplementasi ulang kripto lama, kita delegasikan ke OpenSSH
//! yang sudah terinstall di sistem, dengan opsi kompatibilitas diaktifkan.
//! PTY lokal dibuat via `portable-pty` agar karakter kontrol terminal berfungsi.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use tauri::Emitter;
use tokio::sync::mpsc;

use super::output_processor::SessionOutputPipeline;
use super::{OutputChannel, Session, SessionId};
use crate::session::ssh::{SshAuth, SshParams};

/// Deteksi algoritma kunci legacy yang didukung oleh binary `ssh` sistem.
/// OpenSSH >= 10.0 (mis. Ubuntu 26.04 LTS) menghapus total `ssh-dss` sehingga
/// menyertakan `ssh-dss` akan memicu `Bad key types '+ssh-rsa,ssh-dss'`.
pub(crate) fn legacy_key_algorithms() -> &'static str {
    static ALGOS: OnceLock<&'static str> = OnceLock::new();
    ALGOS.get_or_init(|| {
        if let Ok(out) = std::process::Command::new("ssh").arg("-Q").arg("key").output() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if stdout.lines().any(|line| line.trim() == "ssh-dss") {
                return "+ssh-rsa,ssh-dss";
            }
        }
        "+ssh-rsa"
    })
}

/// Perintah dari trait Session ke thread I/O.
enum Cmd {
    Write(Vec<u8>),
    Close,
}

/// Handle sesi legacy SSH.
pub struct LegacySshSession {
    tx: mpsc::UnboundedSender<Cmd>,
    task: tokio::task::JoinHandle<()>,
    master: Arc<Mutex<Box<dyn portable_pty::MasterPty + Send>>>,
    child: Arc<Mutex<Box<dyn portable_pty::Child + Send>>>,
    redetect_vendor: Arc<AtomicBool>,
}

impl Session for LegacySshSession {
    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        self.tx
            .send(Cmd::Write(data.to_vec()))
            .map_err(|_| "sesi SSH legacy sudah tertutup".to_string())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        if let Ok(m) = self.master.lock() {
            let _ = m.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        let _ = self.tx.send(Cmd::Close);
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
        }
        self.task.abort();
        Ok(())
    }

    fn reset_vendor_detection(&mut self) {
        self.redetect_vendor.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn std::any::Any { self }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
}

/// Connect ke perangkat SSH legacy menggunakan binary `ssh` sistem.
pub async fn open(
    app: tauri::AppHandle,
    id: SessionId,
    params: SshParams,
    known_hosts_path: std::path::PathBuf,
    log_file_path: Option<String>,
    cli_highlight: Arc<AtomicBool>,
    output: OutputChannel,
) -> Result<LegacySshSession, String> {
    // Ekstrak password untuk auto-fill saat prompt muncul
    let password = match &params.auth {
        SshAuth::Password(p) => Some(p.clone()),
        SshAuth::Key { .. } => None,
    };

    // Bangun perintah ssh dengan opsi kompatibilitas legacy.
    // portable_pty CommandBuilder::arg() memodifikasi in-place (tidak return self).
    let mut cmd = CommandBuilder::new("ssh");
    cmd.arg("-tt");
    // Verifikasi host key Trust-On-First-Use (D-25): host baru otomatis diterima
    // & dicatat, host key yang BERUBAH ditolak (peringatan MITM oleh OpenSSH).
    // Pakai file known_hosts milik app, bukan `~/.ssh/known_hosts` sistem.
    cmd.arg("-o"); cmd.arg("StrictHostKeyChecking=accept-new");
    cmd.arg("-o"); cmd.arg(format!("UserKnownHostsFile={}", known_hosts_path.display()));
    cmd.arg("-o"); cmd.arg(
        "KexAlgorithms=+diffie-hellman-group1-sha1,diffie-hellman-group14-sha1,\
         diffie-hellman-group14-sha256,diffie-hellman-group-exchange-sha256",
    );
    let key_algos = legacy_key_algorithms();
    cmd.arg("-o"); cmd.arg(format!("HostKeyAlgorithms={key_algos}"));
    cmd.arg("-o"); cmd.arg("Ciphers=+aes128-cbc,aes256-cbc,3des-cbc,aes128-ctr,aes256-ctr");
    cmd.arg("-o"); cmd.arg(format!("PubkeyAcceptedAlgorithms={key_algos}"));
    cmd.arg("-o"); cmd.arg("ConnectTimeout=30");
    cmd.arg("-o"); cmd.arg("LogLevel=ERROR");
    cmd.arg("-p"); cmd.arg(params.port.to_string());

    // Jika key-based auth, tambahkan path key
    if let SshAuth::Key { ref key_path, .. } = params.auth {
        cmd.arg("-i"); cmd.arg(key_path);
        cmd.arg("-o"); cmd.arg("PasswordAuthentication=no");
    }

    cmd.arg(format!("{}@{}", params.username, params.host));

    // Buat PTY pair
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 })
        .map_err(|e| format!("Gagal membuat PTY: {e}"))?;

    // Jalankan ssh di slave PTY
    let child = pair.slave
        .spawn_command(cmd)
        .map_err(|e| format!("Gagal menjalankan ssh: {e}"))?;
    let child_arc: Arc<Mutex<Box<dyn portable_pty::Child + Send>>> = Arc::new(Mutex::new(child));

    // Simpan master PTY dalam Arc<Mutex<>> agar bisa di-resize dari mana pun
    let master_arc: Arc<Mutex<Box<dyn portable_pty::MasterPty + Send>>> =
        Arc::new(Mutex::new(pair.master));

    // Ambil writer dari master PTY
    let pty_writer = master_arc
        .lock()
        .map_err(|e| format!("Gagal mengunci PTY master: {e}"))?
        .take_writer()
        .map_err(|e| format!("Gagal mengambil PTY writer: {e}"))?;
    let pty_writer = Arc::new(Mutex::new(pty_writer));

    // Ambil reader dari master PTY
    let mut pty_reader = master_arc
        .lock()
        .map_err(|e| format!("Gagal mengunci PTY master: {e}"))?
        .try_clone_reader()
        .map_err(|e| format!("Gagal mengambil PTY reader: {e}"))?;

    // Channel untuk menerima perintah dari UI (write/resize/close)
    let (tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();

    // Channel internal: thread reader -> tokio output task
    let (data_tx, mut data_rx) = mpsc::unbounded_channel::<Option<Vec<u8>>>();

    // --- Thread 1: Membaca output PTY + auto-fill password + Cisco Auto-Enable ---
    let writer_for_pw = pty_writer.clone();
    let data_tx_clone = data_tx;
    let password_clone = password;
    let enable_pw_clone = params.enable_password.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        // Jika tidak ada password, skip deteksi
        let mut password_sent = password_clone.is_none();
        let mut detect_buf: Vec<u8> = Vec::new();
        let mut auto_enable = super::AutoEnableTracker::new(enable_pw_clone);

        loop {
            match pty_reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = data_tx_clone.send(None); // EOF
                    break;
                }
                Ok(n) => {
                    let data = buf[..n].to_vec();

                    // Deteksi prompt password dan kirim otomatis
                    if !password_sent {
                        detect_buf.extend_from_slice(&data);
                        // Jaga buffer agar tidak tumbuh tak terbatas
                        if detect_buf.len() > 8192 {
                            detect_buf.drain(..4096);
                        }
                        let text = String::from_utf8_lossy(&detect_buf).to_lowercase();
                        // Berbagai format prompt password perangkat jaringan
                        if text.contains("password:")
                            || text.contains("password for")
                            || text.contains("'s password")
                        {
                            if let Some(ref pw) = password_clone {
                                if let Ok(mut w) = writer_for_pw.lock() {
                                    let _ = w.write_all(pw.as_bytes());
                                    let _ = w.write_all(b"\r");
                                }
                            }
                            password_sent = true;
                            detect_buf.clear();
                        }
                    } else if let Some(reply) = auto_enable.feed(&data) {
                        if let Ok(mut w) = writer_for_pw.lock() {
                            let _ = w.write_all(&reply);
                        }
                    }

                    let _ = data_tx_clone.send(Some(data));
                }
            }
        }
    });

    // --- Thread 2 (tokio task): Meneruskan perintah write/close ke PTY ---
    let writer_for_cmds = pty_writer.clone();
    let child_for_cmds = child_arc.clone();
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                Cmd::Write(data) => {
                    if let Ok(mut w) = writer_for_cmds.lock() {
                        let _ = w.write_all(&data);
                    }
                }
                Cmd::Close => {
                    if let Ok(mut c) = child_for_cmds.lock() {
                        let _ = c.kill();
                    }
                    break;
                }
            }
        }
    });

    // Persiapkan log file jika diminta
    let log_file = if let Some(path) = log_file_path {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
            .map(|f| Arc::new(Mutex::new(f)))
    } else {
        None
    };

    // --- Tokio task utama: relay output dari PTY ke frontend ---
    let (mut pipeline, redetect_vendor) =
        SessionOutputPipeline::new(id, output, cli_highlight);
    let child_for_task = child_arc.clone();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = async {
                    if let Some(deadline) = pipeline.next_flush_deadline() {
                        tokio::time::sleep_until(deadline).await;
                    }
                }, if pipeline.next_flush_deadline().is_some() => {
                    pipeline.flush();
                },
                maybe_data = data_rx.recv() => match maybe_data {
                    Some(None) | None => {
                        pipeline.send_raw(b"\r\n[koneksi ditutup]\r\n");
                        break;
                    }
                    Some(Some(data)) => {
                        if let Some(ref file) = log_file {
                            if let Ok(mut f) = file.lock() {
                                use std::io::Write as _;
                                let _ = f.write_all(&data);
                            }
                        }
                        pipeline.send_processed(&data);
                    }
                }
            }
        }
        if let Ok(mut c) = child_for_task.lock() {
            let _ = c.kill();
        }
        let _ = app.emit("session-terminated", id);
    });

    Ok(LegacySshSession { tx, task, master: master_arc, child: child_arc, redetect_vendor })
}

#[cfg(test)]
mod tests {
    use super::legacy_key_algorithms;

    #[test]
    fn test_legacy_key_algorithms_accepted_by_system_ssh() {
        let algos = legacy_key_algorithms();
        assert!(algos.starts_with("+ssh-rsa"));

        // Pastikan binary `ssh` sistem menerima opsi HostKeyAlgorithms & PubkeyAcceptedAlgorithms
        // tanpa error "Bad key types".
        if let Ok(out) = std::process::Command::new("ssh")
            .arg("-G")
            .arg("-o")
            .arg(format!("HostKeyAlgorithms={algos}"))
            .arg("-o")
            .arg(format!("PubkeyAcceptedAlgorithms={algos}"))
            .arg("example.com")
            .output()
        {
            assert!(
                out.status.success(),
                "ssh -G gagal dengan algoritma {algos}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
