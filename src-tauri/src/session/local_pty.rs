//! Sesi terminal lokal: menjalankan shell sistem ($SHELL atau /bin/bash)
//! menggunakan portable-pty sebagai pseudo-terminal penuh (xterm-256color).
//! Byte I/O diteruskan ke UI persis seperti sesi SSH/Telnet.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};

use super::output_processor::SessionOutputPipeline;
use super::{OutputChannel, Session, SessionId};

pub struct LocalPtySession {
    /// id sesi (dipakai untuk identifikasi, prefiks _ agar tidak picu dead_code warning).
    _id: SessionId,
    /// Writer untuk mengirim keystroke ke shell.
    writer: Box<dyn Write + Send>,
    /// Master PTY disimpan agar bisa di-resize & tetap hidup selama sesi aktif.
    master: Box<dyn portable_pty::MasterPty + Send>,
    /// Handle child process; drop-nya akan mengakhiri proses shell.
    _child: Box<dyn portable_pty::Child + Send + Sync>,
    redetect_vendor: Arc<AtomicBool>,
}

impl LocalPtySession {
    /// Buka sesi PTY lokal. Langsung spawn thread pembaca output.
    pub fn new(
        id: SessionId,
        output: OutputChannel,
        cli_highlight: Arc<AtomicBool>,
        cols: u16,
        rows: u16,
    ) -> Result<Self, String> {
        let pty_system = NativePtySystem::default();

        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("Gagal membuka PTY lokal: {e}"))?;

        // Deteksi shell default dari env; fallback ke /bin/bash
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
        let mut cmd = CommandBuilder::new(&shell);
        // Pastikan terminal identifier diset agar program seperti htop / vim bekerja
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("Gagal menjalankan shell '{shell}': {e}"))?;

        // Reader diclone sebelum writer di-take agar keduanya bisa dipakai
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("Gagal membuat reader PTY: {e}"))?;

        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("Gagal membuat writer PTY: {e}"))?;

        let (mut pipeline, redetect_vendor) =
            SessionOutputPipeline::new(id, output, cli_highlight);
        let (data_tx, mut data_rx) = tokio::sync::mpsc::unbounded_channel::<Option<Vec<u8>>>();

        // Thread terpisah: terus baca output PTY → teruskan ke task Tokio untuk batching
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = data_tx.send(None);
                        break;
                    }
                    Ok(n) => {
                        if data_tx.send(Some(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        tauri::async_runtime::spawn(async move {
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
                        Some(Some(bytes)) => pipeline.send_processed(&bytes),
                        Some(None) | None => {
                            pipeline.flush();
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            _id: id,
            writer,
            master: pair.master,
            _child: child,
            redetect_vendor,
        })
    }
}

impl Session for LocalPtySession {
    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        self.writer
            .write_all(data)
            .map_err(|e| format!("Gagal menulis ke PTY lokal: {e}"))
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("Gagal resize PTY lokal: {e}"))
    }

    fn close(&mut self) -> Result<(), String> {
        // Kirim sinyal EOF ke shell (ctrl-d) agar shell keluar dengan bersih;
        // jika gagal tidak masalah — _child akan di-drop dan OS membersihkan.
        let _ = self.writer.write_all(b"\x04");
        Ok(())
    }

    fn reset_vendor_detection(&mut self) {
        self.redetect_vendor.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
