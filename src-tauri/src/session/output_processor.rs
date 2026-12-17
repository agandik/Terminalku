//! Pemroses stream output terminal di Rust:
//! 1. Pewarnaan sintaks Network CLI (IP, Subnet Mask, Interface, Keyword) secara single-pass
//!    tanpa merusak sekuens ANSI/VT100 yang sudah ada dan otomatis nonaktif saat alternate screen
//!    (`vim`, `htop`, `less`) aktif.
//! 2. Deteksi pasif vendor/OS perangkat dari banner & prompt awal CLI (menggantikan regex di JS).

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;

use super::{is_cli_prompt_with_suffix, OutputChannel, SessionId, SessionOutput};

const COLOR_SUBNET: &[u8] = b"\x1b[38;2;187;154;247m";
const COLOR_IPV4: &[u8] = b"\x1b[38;2;255;82;123;1m";
const COLOR_IFACE: &[u8] = b"\x1b[38;2;0;230;118;1m";
const COLOR_KEYWORD: &[u8] = b"\x1b[38;2;125;207;255m";
const COLOR_RESET: &[u8] = b"\x1b[0m";

const VENDOR_BUF_MAX_BYTES: usize = 4096;
const BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(12);
const BATCH_MAX_BYTES: usize = 32 * 1024;
const BATCH_SHRINK_THRESHOLD: usize = 64 * 1024;
const BATCH_SHRINK_CAPACITY: usize = 16 * 1024;

/// Pipeline output per sesi: menjalankan deteksi vendor pasif + CLI highlight + adaptive IPC batching.
pub struct SessionOutputPipeline {
    id: SessionId,
    output: OutputChannel,
    highlight_enabled: Arc<AtomicBool>,
    redetect_requested: Arc<AtomicBool>,
    in_alt_screen: bool,
    vendor_detected: bool,
    vendor_buf: String,
    pending: Vec<u8>,
    pending_vendor: Option<String>,
    last_flush_at: Option<Instant>,
    flush_deadline: Option<tokio::time::Instant>,
}

impl SessionOutputPipeline {
    pub fn new(
        id: SessionId,
        output: OutputChannel,
        highlight_enabled: Arc<AtomicBool>,
    ) -> (Self, Arc<AtomicBool>) {
        let redetect_requested = Arc::new(AtomicBool::new(false));
        let pipeline = Self {
            id,
            output,
            highlight_enabled,
            redetect_requested: redetect_requested.clone(),
            in_alt_screen: false,
            vendor_detected: false,
            vendor_buf: String::new(),
            pending: Vec::with_capacity(4096),
            pending_vendor: None,
            last_flush_at: None,
            flush_deadline: None,
        };
        (pipeline, redetect_requested)
    }

    /// Evaluasi deteksi vendor pasif + pewarnaan CLI, lalu kumpulkan ke buffer batch adaptif:
    /// - Chunk interaktif pertama (setelah jeda >= 12ms) langsung di-flush (latensi 0ms).
    /// - Burst output besar digabung hingga 12ms atau 32KiB sebelum dikirim ke WebView.
    pub fn send_processed(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }

        if self.redetect_requested.swap(false, Ordering::Relaxed) {
            self.vendor_detected = false;
            self.vendor_buf.clear();
        }

        if !self.vendor_detected {
            if self.vendor_buf.len() < VENDOR_BUF_MAX_BYTES {
                let raw_lossy = String::from_utf8_lossy(data);
                let clean = strip_ansi_for_detect(&raw_lossy);
                let remaining = VENDOR_BUF_MAX_BYTES - self.vendor_buf.len();
                if clean.len() <= remaining {
                    self.vendor_buf.push_str(&clean);
                } else {
                    let take_end = clean
                        .char_indices()
                        .map(|(i, _)| i)
                        .take_while(|&i| i <= remaining)
                        .last()
                        .unwrap_or(0);
                    self.vendor_buf.push_str(&clean[..take_end]);
                }
            }
            if let Some(vendor) = detect_vendor_from_output(&self.vendor_buf) {
                self.vendor_detected = true;
                self.pending_vendor = Some(vendor.to_string());
            }
        }

        let enabled = self.highlight_enabled.load(Ordering::Relaxed);
        let processed = process_cli_highlight(data, enabled, &mut self.in_alt_screen);
        self.pending.extend_from_slice(processed.as_ref());

        let idle_elapsed = self
            .last_flush_at
            .is_none_or(|t| t.elapsed() >= BATCH_FLUSH_INTERVAL);
        if self.pending.len() >= BATCH_MAX_BYTES || self.pending_vendor.is_some() || idle_elapsed {
            self.flush();
        } else if self.flush_deadline.is_none() {
            self.flush_deadline = Some(tokio::time::Instant::now() + BATCH_FLUSH_INTERVAL);
        }
    }

    /// Deadline timer flush berikutnya untuk dipakai di `tokio::select!`.
    pub fn next_flush_deadline(&self) -> Option<tokio::time::Instant> {
        self.flush_deadline
    }

    /// Kirim sisa buffer batch yang tertunda ke frontend seketika.
    pub fn flush(&mut self) {
        self.flush_deadline = None;
        if self.pending.is_empty() && self.pending_vendor.is_none() {
            return;
        }
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(&self.pending);
        let detected_vendor = self.pending_vendor.take();
        self.pending.clear();
        if self.pending.capacity() > BATCH_SHRINK_THRESHOLD {
            self.pending.shrink_to(BATCH_SHRINK_CAPACITY);
        }
        self.last_flush_at = Some(Instant::now());
        let _ = self.output.send(SessionOutput {
            session_id: self.id,
            data_b64,
            detected_vendor,
        });
    }

    /// Kirim pesan status sistem internal (mis. `[koneksi ditutup]`) apa adanya tanpa highlight/deteksi.
    pub fn send_raw(&mut self, data: &[u8]) {
        self.flush();
        if data.is_empty() {
            return;
        }
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let _ = self.output.send(SessionOutput {
            session_id: self.id,
            data_b64,
            detected_vendor: None,
        });
    }
}

// ─── Pelacakan Sekuens ANSI & Alternate Screen ──────────────────────────────

/// Hitung panjang sekuens escape starting at `bytes[start] == 0x1B`, dan perbarui
/// status `in_alt_screen` untuk CSI `?1049h`/`?47h`/`?1047h` dan `?1049l`/`?47l`/`?1047l`.
fn parse_escape_len(bytes: &[u8], start: usize, in_alt_screen: &mut bool) -> usize {
    if start + 1 >= bytes.len() {
        return 1;
    }
    match bytes[start + 1] {
        b'[' => {
            // CSI: ESC [ <params> <final 0x40..=0x7E>
            let mut j = start + 2;
            while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                j += 1;
            }
            let params = &bytes[start + 2..j];
            let final_byte = if j < bytes.len() {
                let fb = bytes[j];
                j += 1;
                Some(fb)
            } else {
                None
            };
            if let Some(fb @ (b'h' | b'l')) = final_byte {
                if let Some(rest) = params.strip_prefix(b"?") {
                    for part in rest.split(|&c| c == b';') {
                        if matches!(part, b"1049" | b"47" | b"1047") {
                            *in_alt_screen = fb == b'h';
                        }
                    }
                }
            }
            j - start
        }
        b']' => {
            // OSC: ESC ] ... (BEL | ESC \)
            let mut j = start + 2;
            while j < bytes.len() {
                if bytes[j] == 0x07 {
                    j += 1;
                    break;
                }
                if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                    j += 2;
                    break;
                }
                j += 1;
            }
            j - start
        }
        b'(' | b')' | b'*' | b'+' => {
            if start + 2 < bytes.len() {
                3
            } else {
                2
            }
        }
        _ => 2,
    }
}

/// Bersihkan escape ANSI untuk analisis teks deteksi vendor.
pub fn strip_ansi_for_detect(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut dummy_alt = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1B {
            i += parse_escape_len(bytes, i, &mut dummy_alt);
            continue;
        }
        if matches!(b, 0x00 | 0x07 | 0x0E | 0x0F) {
            i += 1;
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

// ─── Highlighter Sintaks Network CLI Single-Pass ────────────────────────────

/// Proses chunk byte output untuk pewarnaan sintaks Network CLI.
/// Mengembalikan `Cow::Borrowed` (zero allocation) bila highlight nonaktif,
/// sedang berada di alternate screen (`vim`/`htop`), atau tidak ada token yang cocok.
pub fn process_cli_highlight<'a>(
    data: &'a [u8],
    enabled: bool,
    in_alt_screen: &mut bool,
) -> Cow<'a, [u8]> {
    if data.is_empty() {
        return Cow::Borrowed(data);
    }

    if !enabled {
        // Tetap lacak status alt-screen meskipun highlight dimatikan saat ini.
        let mut i = 0;
        while i < data.len() {
            if data[i] == 0x1B {
                i += parse_escape_len(data, i, in_alt_screen);
            } else {
                i += 1;
            }
        }
        return Cow::Borrowed(data);
    }

    let mut out: Option<Vec<u8>> = None;
    let mut copied_up_to = 0usize;
    let mut last_escape_end = 0usize;
    let mut i = 0usize;

    while i < data.len() {
        let b = data[i];
        if b == 0x1B {
            i += parse_escape_len(data, i, in_alt_screen);
            last_escape_end = i;
            continue;
        }

        if *in_alt_screen || b < 0x20 || b >= 0x80 {
            i += 1;
            continue;
        }

        if let Some((end, color)) = try_match_highlight_token(data, i, last_escape_end) {
            let buf = out.get_or_insert_with(|| Vec::with_capacity(data.len() + 128));
            buf.extend_from_slice(&data[copied_up_to..i]);
            buf.extend_from_slice(color);
            buf.extend_from_slice(&data[i..end]);
            buf.extend_from_slice(COLOR_RESET);
            copied_up_to = end;
            i = end;
            continue;
        }

        i += 1;
    }

    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&data[copied_up_to..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(data),
    }
}

#[inline]
fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_ip_boundary_bad(b: u8) -> bool {
    is_word_char(b) || b == b'.'
}

fn try_match_highlight_token(
    data: &[u8],
    i: usize,
    last_escape_end: usize,
) -> Option<(usize, &'static [u8])> {
    let prev = if i > last_escape_end {
        Some(data[i - 1])
    } else {
        None
    };

    // 1. IPv4 / Subnet Mask (dimulai dengan digit ASCII)
    if data[i].is_ascii_digit() && !prev.is_some_and(is_ip_boundary_bad) {
        if let Some((end, is_subnet)) = match_ipv4(data, i) {
            return Some((end, if is_subnet { COLOR_SUBNET } else { COLOR_IPV4 }));
        }
    }

    // Untuk interface & keyword, pastikan berada pada batas kata awal
    if prev.is_some_and(|p| is_word_char(p) || p == b'-') {
        return None;
    }

    if data[i].is_ascii_alphabetic() {
        // 2. Nama Interface (mis. `interface Vlan521`, `GigabitEthernet0/1`, `ge-0/0/0`, `eth0`)
        if let Some(end) = match_interface(data, i) {
            return Some((end, COLOR_IFACE));
        }

        // 3. Keyword CLI jaringan (mis. `no shutdown`, `ip address`, `switchport`)
        if let Some(end) = match_keyword(data, i) {
            return Some((end, COLOR_KEYWORD));
        }
    }

    None
}

fn parse_octet(data: &[u8], start: usize) -> Option<(u8, usize)> {
    let mut val: u16 = 0;
    let mut len = 0usize;
    while start + len < data.len() && data[start + len].is_ascii_digit() && len < 3 {
        val = val * 10 + (data[start + len] - b'0') as u16;
        len += 1;
    }
    if len == 0 || val > 255 {
        return None;
    }
    Some((val as u8, start + len))
}

fn match_ipv4(data: &[u8], start: usize) -> Option<(usize, bool)> {
    let (o1, mut pos) = parse_octet(data, start)?;
    for _ in 0..3 {
        if pos >= data.len() || data[pos] != b'.' {
            return None;
        }
        pos += 1;
        let (_, next_pos) = parse_octet(data, pos)?;
        pos = next_pos;
    }
    if pos < data.len() && is_ip_boundary_bad(data[pos]) {
        return None;
    }
    Some((pos, o1 == 255))
}

fn starts_with_ignore_ascii_case(slice: &[u8], pat: &[u8]) -> bool {
    slice.len() >= pat.len() && slice[..pat.len()].eq_ignore_ascii_case(pat)
}

fn match_interface(data: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;

    // Opsional prefiks "interface "
    if starts_with_ignore_ascii_case(&data[pos..], b"interface") {
        let after_kw = pos + b"interface".len();
        if after_kw < data.len() && matches!(data[after_kw], b' ' | b'\t') {
            let mut ws = after_kw;
            while ws < data.len() && matches!(data[ws], b' ' | b'\t') {
                ws += 1;
            }
            pos = ws;
        }
    }

    const LONG_PREFIXES: &[&[u8]] = &[
        b"tengigabitethernet",
        b"gigabitethernet",
        b"fastethernet",
        b"port-channel",
        b"ethernet",
        b"loopback",
        b"serial",
        b"vlan",
    ];

    for prefix in LONG_PREFIXES {
        if starts_with_ignore_ascii_case(&data[pos..], prefix) {
            let mut end = pos + prefix.len();
            while end < data.len() && matches!(data[end], b'0'..=b'9' | b'/' | b'.' | b':') {
                end += 1;
            }
            if end < data.len() && is_word_char(data[end]) {
                return None;
            }
            return Some(end);
        }
    }

    const SHORT_PREFIXES: &[&[u8]] = &[b"wlan", b"eth", b"ge", b"xe", b"et"];
    for prefix in SHORT_PREFIXES {
        if starts_with_ignore_ascii_case(&data[pos..], prefix) {
            let after = pos + prefix.len();
            let has_digit = after < data.len() && data[after].is_ascii_digit();
            let has_dash_digit = after + 1 < data.len()
                && data[after] == b'-'
                && data[after + 1].is_ascii_digit();
            if has_digit || has_dash_digit {
                let mut end = if has_dash_digit { after + 2 } else { after + 1 };
                while end < data.len()
                    && matches!(data[end], b'0'..=b'9' | b'/' | b'.' | b':' | b'-')
                {
                    end += 1;
                }
                if end < data.len() && is_word_char(data[end]) {
                    return None;
                }
                return Some(end);
            }
        }
    }

    None
}

fn match_keyword_phrase(data: &[u8], start: usize, words: &[&[u8]]) -> Option<usize> {
    let mut pos = start;
    for (idx, word) in words.iter().enumerate() {
        if idx > 0 {
            if pos >= data.len() || !matches!(data[pos], b' ' | b'\t') {
                return None;
            }
            while pos < data.len() && matches!(data[pos], b' ' | b'\t') {
                pos += 1;
            }
        }
        if !starts_with_ignore_ascii_case(&data[pos..], word) {
            return None;
        }
        pos += word.len();
    }
    if pos < data.len() && (is_word_char(data[pos]) || data[pos] == b'-') {
        return None;
    }
    Some(pos)
}

fn match_keyword(data: &[u8], start: usize) -> Option<usize> {
    const PHRASES: &[&[&[u8]]] = &[
        &[b"no", b"ip", b"address"],
        &[b"no", b"cdp", b"enable"],
        &[b"no", b"proxy-arp"],
        &[b"no", b"shutdown"],
        &[b"ip", b"access-group"],
        &[b"ip", b"address"],
        &[b"storm-control"],
        &[b"description"],
        &[b"switchport"],
        &[b"standby"],
        &[b"shutdown"],
    ];

    for phrase in PHRASES {
        if let Some(end) = match_keyword_phrase(data, start, phrase) {
            return Some(end);
        }
    }
    None
}

// ─── Deteksi Otomatis Vendor / OS Perangkat ────────────────────────────────

/// Deteksi vendor/OS perangkat dari akumulasi output banner & prompt awal CLI.
pub fn detect_vendor_from_output(text: &str) -> Option<&'static str> {
    let clean = strip_ansi_for_detect(text);
    if clean.len() < 2 {
        return None;
    }
    let lower = clean.to_ascii_lowercase();

    // 1. Linux / Unix (diuji pertama agar bebas false-positive saat pakai htop/systemctl)
    if contains_any(
        &lower,
        &[
            "ubuntu",
            "debian",
            "centos",
            "red hat",
            "fedora",
            "alpine",
            "linux",
            "gnu/linux",
            "htop",
            "systemctl",
        ],
    ) || has_linux_shell_prompt(&clean)
    {
        return Some("linux");
    }

    // 2. Cisco NX-OS
    if contains_any(&lower, &["nx-os", "nexus"]) {
        return Some("cisco_nxos");
    }

    // 3. Cisco Switch / Router (banner & hostname prompt)
    let has_cisco_banner = contains_any(
        &lower,
        &[
            "cisco",
            "catalyst",
            "c2960",
            "c3560",
            "c3750",
            "c3850",
            "c9200",
            "c9300",
            "c9500",
            "ws-c",
            "user access verification",
        ],
    );
    let has_sw_prompt = has_cisco_style_prompt_matching(&lower, &["sw", "switch", "mmr"]);
    let has_rtr_prompt = has_cisco_style_prompt_matching(&lower, &["router", "rtr"]);

    if has_cisco_banner || has_sw_prompt {
        let is_switch_indicator = contains_any(
            &lower,
            &[
                "sw",
                "switch",
                "mmr",
                "catalyst",
                "c29",
                "c35",
                "c37",
                "c38",
                "c92",
                "c93",
                "c95",
                "vlan",
                "trunk",
                "spanning-tree",
                "mac address",
            ],
        ) || has_sw_prompt;
        let is_router_indicator =
            has_word_any(&lower, &["router", "rtr", "isr", "asr", "c7600", "c7200"])
                || has_rtr_prompt;

        if is_switch_indicator && !is_router_indicator {
            return Some("cisco_ios_switch");
        }
        if is_router_indicator {
            return Some("cisco_ios_router");
        }
        return Some("cisco_ios_switch");
    }

    // 4. Heuristik prompt Cisco Switch / Router tanpa kata "Cisco"
    if has_sw_prompt {
        return Some("cisco_ios_switch");
    }
    if has_rtr_prompt {
        return Some("cisco_ios_router");
    }

    // 5. MikroTik RouterOS
    if contains_any(&lower, &["mikrotik routeros", "mikrotik"]) || has_mikrotik_prompt(&clean) {
        return Some("mikrotik");
    }

    // 6. Huawei VRP
    let is_huawei_banner = contains_any(
        &lower,
        &[
            "vrp (r) software",
            "vrp(r) software",
            "huawei versatile routing",
            "huawei technologies",
            "display current-configuration",
        ],
    );
    let is_huawei_prompt = has_huawei_prompt(&clean)
        && !contains_any(
            &lower,
            &["linux", "ubuntu", "debian", "centos", "htop", "systemd", "wineserver", "snap"],
        );
    if is_huawei_banner || is_huawei_prompt {
        return Some("huawei_vrp");
    }

    // 7. Juniper JunOS
    if contains_any(&lower, &["junos", "juniper"]) || has_juniper_prompt(&clean) {
        return Some("juniper_junos");
    }

    // 8. Fallback prompt umum Cisco CLI (`#` atau `>`)
    if let Some(last_line) = clean.rsplit(['\r', '\n']).map(str::trim).find(|l| !l.is_empty()) {
        if is_cli_prompt_with_suffix(last_line, '#')
            || is_cli_prompt_with_suffix(last_line, '>')
        {
            return Some("cisco_ios_switch");
        }
    }

    None
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn has_word_any(haystack: &str, words: &[&str]) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| words.contains(&tok))
}

fn has_linux_shell_prompt(text: &str) -> bool {
    for raw_line in text.split(['\r', '\n']) {
        let line = raw_line.trim();
        if let Some(at) = line.find('@') {
            let user = &line[..at];
            if user.is_empty() || !user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                continue;
            }
            if let Some(colon) = line[at + 1..].find(':') {
                let host = &line[at + 1..at + 1 + colon];
                if host.is_empty()
                    || !host
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                {
                    continue;
                }
                let after = line[at + 1 + colon + 1..].trim_start();
                if after.starts_with(['~', '/', '#', '$']) {
                    return true;
                }
            }
        }
    }
    false
}

fn has_cisco_style_prompt_matching(lower: &str, tags: &[&str]) -> bool {
    for raw_line in lower.split(['\r', '\n']) {
        let t = raw_line.trim();
        if t.len() < 2 || t.starts_with('<') || t.starts_with('[') {
            continue;
        }
        if !(t.ends_with('#') || t.ends_with('>')) {
            continue;
        }
        let stem = &t[..t.len() - 1];
        if stem.contains(char::is_whitespace) || stem.len() > 64 {
            continue;
        }
        if tags.iter().any(|tag| stem.contains(tag)) {
            return true;
        }
    }
    false
}

fn has_mikrotik_prompt(text: &str) -> bool {
    for raw_line in text.split(['\r', '\n']) {
        let t = raw_line.trim();
        if t.starts_with('[') && (t.ends_with("] >") || t.ends_with("]>")) && t.contains('@') {
            return true;
        }
    }
    false
}

fn has_huawei_prompt(text: &str) -> bool {
    for raw_line in text.split(['\r', '\n']) {
        let t = raw_line.trim();
        if t.len() < 4 || t.len() > 34 {
            continue;
        }
        let inner = if t.starts_with('<') && t.ends_with('>') {
            &t[1..t.len() - 1]
        } else if t.starts_with('[') && t.ends_with(']') {
            &t[1..t.len() - 1]
        } else {
            continue;
        };
        if inner.len() >= 2
            && inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'))
            && inner.chars().any(|c| c.is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}

fn has_juniper_prompt(text: &str) -> bool {
    for raw_line in text.split(['\r', '\n']) {
        let t = raw_line.trim();
        if t.starts_with('[') || !t.ends_with('>') {
            continue;
        }
        let body = &t[..t.len() - 1];
        if let Some((user, host)) = body.split_once('@') {
            if !user.is_empty()
                && !host.is_empty()
                && !body.contains(char::is_whitespace)
                && !host.contains(':')
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hl(input: &str) -> String {
        let mut alt = false;
        let out = process_cli_highlight(input.as_bytes(), true, &mut alt);
        String::from_utf8(out.into_owned()).unwrap()
    }

    #[test]
    fn test_highlight_ips_subnets_interfaces_and_keywords() {
        let sample = "interface Vlan521\r\n description Uplink Core\r\n ip address 122.102.52.1 255.255.255.192\r\n no shutdown\r\n";
        let out = hl(sample);

        assert!(out.contains("\x1b[38;2;0;230;118;1minterface Vlan521\x1b[0m"));
        assert!(out.contains("\x1b[38;2;125;207;255mdescription\x1b[0m"));
        assert!(out.contains("\x1b[38;2;125;207;255mip address\x1b[0m"));
        assert!(out.contains("\x1b[38;2;255;82;123;1m122.102.52.1\x1b[0m"));
        assert!(out.contains("\x1b[38;2;187;154;247m255.255.255.192\x1b[0m"));
        assert!(out.contains("\x1b[38;2;125;207;255mno shutdown\x1b[0m"));

        // Variasi interface Juniper/Linux/Cisco
        assert!(hl("ge-0/0/0").contains("\x1b[38;2;0;230;118;1mge-0/0/0\x1b[0m"));
        assert!(hl("eth0").contains("\x1b[38;2;0;230;118;1meth0\x1b[0m"));
        assert!(hl("TenGigabitEthernet5/3").contains("\x1b[38;2;0;230;118;1mTenGigabitEthernet5/3\x1b[0m"));
        // Kata biasa seperti "get" / "ethernet header" tidak boleh terpotong aneh
        assert!(!hl("get status").contains("\x1b["));
    }

    #[test]
    fn test_does_not_highlight_oids_or_invalid_ips() {
        let oid = "SNMPv2-SMI::enterprises.9.9.109 = 1.3.6.1.4.1.9";
        assert_eq!(hl(oid), oid);

        let bad_ip = "999.1.2.3 10.20.30.300";
        assert_eq!(hl(bad_ip), bad_ip);
    }

    #[test]
    fn test_preserves_existing_ansi_sequences() {
        // Warna RGB yang sudah ada tidak boleh rusak atau di-match angka parameternya
        let colored = "\x1b[38;2;255;0;0m10.10.10.1\x1b[0m";
        let out = hl(colored);
        assert_eq!(
            out,
            "\x1b[38;2;255;0;0m\x1b[38;2;255;82;123;1m10.10.10.1\x1b[0m\x1b[0m"
        );
    }

    #[test]
    fn test_alternate_screen_pauses_highlight_and_resumes() {
        let mut alt = false;
        let enter_vim = "\x1b[?1049hinterface Vlan10 10.0.0.1\x1b[?1049l";
        let out = process_cli_highlight(enter_vim.as_bytes(), true, &mut alt);
        assert!(!alt);
        // Tidak boleh menyisipkan warna selama di dalam alt-screen
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(String::from_utf8_lossy(out.as_ref()), enter_vim);

        // Setelah keluar alt-screen, highlight normal aktif kembali
        let after = process_cli_highlight(b"ip address 10.0.0.1 255.255.255.0", true, &mut alt);
        assert!(matches!(after, Cow::Owned(_)));
        assert!(String::from_utf8_lossy(after.as_ref()).contains("\x1b[38;2;255;82;123;1m10.0.0.1\x1b[0m"));
    }

    #[test]
    fn test_disabled_highlight_returns_borrowed_zero_alloc_and_preserves_utf8() {
        let mut alt = false;
        let msg = "Perangkat terhubung ✓ 10.10.10.1";
        let out_off = process_cli_highlight(msg.as_bytes(), false, &mut alt);
        assert!(matches!(out_off, Cow::Borrowed(_)));

        let out_on = hl(msg);
        assert!(out_on.contains("Perangkat terhubung ✓ "));
        assert!(out_on.contains("\x1b[38;2;255;82;123;1m10.10.10.1\x1b[0m"));
    }

    #[test]
    fn test_detect_vendor_from_output_all_vendors() {
        assert_eq!(detect_vendor_from_output("diki@DiQ:~$ "), Some("linux"));
        assert_eq!(
            detect_vendor_from_output("Welcome to Ubuntu 24.04.1 LTS (GNU/Linux)"),
            Some("linux")
        );
        assert_eq!(
            detect_vendor_from_output("Cisco Nexus Operating System (NX-OS) Software\nN9K#"),
            Some("cisco_nxos")
        );
        assert_eq!(detect_vendor_from_output("Cisco IOS C2960\r\nSWACC3#"), Some("cisco_ios_switch"));
        assert_eq!(detect_vendor_from_output("sw-mmr#"), Some("cisco_ios_switch"));
        assert_eq!(
            detect_vendor_from_output("Router-Megaxus-IDC3D#"),
            Some("cisco_ios_router")
        );
        assert_eq!(
            detect_vendor_from_output("\x1b[1;36m[Diki@SW.Storage1.Main]\x1b[0m > "),
            Some("mikrotik")
        );
        assert_eq!(detect_vendor_from_output("<HUAWEI>"), Some("huawei_vrp"));
        // Progress bar htop tidak boleh terdeteksi sebagai Huawei prompt
        assert_eq!(
            detect_vendor_from_output("[|||||||||||     20%] htop"),
            Some("linux")
        );
        assert_eq!(detect_vendor_from_output("diki@ex4300>"), Some("juniper_junos"));
    }

    #[test]
    fn test_adaptive_ipc_batching_logic() {
        let sent_chunks: Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sent_clone = sent_chunks.clone();
        let ch: OutputChannel = tauri::ipc::Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json) {
                    if let Some(b64) = val.get("data_b64").and_then(|v| v.as_str()) {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .unwrap_or_default();
                        sent_clone.lock().unwrap().push(bytes);
                    }
                }
            }
            Ok(())
        });

        let flag = Arc::new(AtomicBool::new(false));
        let (mut pipeline, _) = SessionOutputPipeline::new(1, ch, flag);

        // Chunk 1: interaktif -> harus langsung flush (0ms)
        pipeline.send_processed(b"a");
        assert!(pipeline.next_flush_deadline().is_none());
        assert_eq!(sent_chunks.lock().unwrap().len(), 1);

        // Chunk 2 & 3 beruntun dalam <12ms -> harus digabung ke pending
        pipeline.send_processed(b"b");
        pipeline.send_processed(b"c");
        assert!(pipeline.next_flush_deadline().is_some());
        assert_eq!(sent_chunks.lock().unwrap().len(), 1);

        // Flush manual -> menggabungkan b + c dalam 1 frame IPC
        pipeline.flush();
        assert!(pipeline.next_flush_deadline().is_none());
        assert_eq!(sent_chunks.lock().unwrap().len(), 2);
        assert_eq!(sent_chunks.lock().unwrap()[1], b"bc");

        // Chunk besar >= 32KiB -> harus langsung flush tanpa menunggu timer
        let big = vec![b'x'; BATCH_MAX_BYTES];
        pipeline.send_processed(&big);
        assert!(pipeline.next_flush_deadline().is_none());
        assert_eq!(sent_chunks.lock().unwrap().len(), 3);
        assert_eq!(sent_chunks.lock().unwrap()[2].len(), BATCH_MAX_BYTES);
    }
}
