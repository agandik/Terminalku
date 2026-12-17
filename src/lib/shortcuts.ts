import type { Language } from "./i18n";

export interface ShortcutItem {
  keys: string[];
  description: string;
}

export interface ShortcutGroup {
  title: string;
  items: ShortcutItem[];
}

const CTRL_PLAIN_KEYS = new Set([
  "b",
  "f",
  "k",
  ",",
  "/",
  "\\",
  "=",
  "+",
  "-",
  "0",
  "1",
  "2",
  "3",
  "4",
  "5",
  "6",
  "7",
  "8",
  "9",
]);

const CTRL_PLAIN_CODES = new Set([
  "Comma",
  "Slash",
  "Backslash",
  "Equal",
  "Minus",
  "NumpadAdd",
  "NumpadSubtract",
  "Digit0",
  "Numpad0",
]);

const CTRL_SHIFT_KEYS = new Set([
  "t",
  "l",
  "n",
  "w",
  "p",
  "m",
  "r",
  "f",
  "o",
  "c",
  "v",
  "|",
  "\\",
  "+",
]);

const CTRL_SHIFT_CODES = new Set(["Backslash", "Equal"]);

/**
 * Menentukan apakah event keyboard termasuk shortcut level aplikasi
 * agar xterm.js tidak meneruskan karakter kontrol ke sesi terminal remote.
 */
export function isAppShortcutEvent(
  e: KeyboardEvent,
  appLockEnabled: boolean,
): boolean {
  if (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
    if (e.key === "F1" || e.key === "F11") {
      return true;
    }
  }

  if ((e.ctrlKey || e.metaKey) && !e.altKey) {
    const key = e.key.toLowerCase();

    if (!e.shiftKey) {
      if (
        CTRL_PLAIN_KEYS.has(key) ||
        CTRL_PLAIN_CODES.has(e.code) ||
        e.key === "Tab" ||
        e.key === "PageUp" ||
        e.key === "PageDown"
      ) {
        return true;
      }
      if (key === "l" && appLockEnabled) {
        return true;
      }
    } else {
      if (
        CTRL_SHIFT_KEYS.has(key) ||
        CTRL_SHIFT_CODES.has(e.code) ||
        e.key === "Tab"
      ) {
        return true;
      }
    }
  }

  return false;
}

export function getShortcutGroups(lang: Language): ShortcutGroup[] {
  if (lang === "en") {
    return [
      {
        title: "General & Navigation",
        items: [
          { keys: ["Esc"], description: "Close active modal, dialog, popover, or side panel" },
          { keys: ["Ctrl", ","], description: "Open Application Settings (Config)" },
          { keys: ["Ctrl", "K"], description: "Open Command Palette" },
          { keys: ["Ctrl", "/"], description: "Toggle Keyboard Shortcuts (or F1)" },
          { keys: ["F11"], description: "Toggle Fullscreen window" },
          { keys: ["Ctrl", "L"], description: "Lock application (when App Lock is enabled)" },
        ],
      },
      {
        title: "Tabs & Sessions",
        items: [
          { keys: ["Ctrl", "Shift", "T"], description: "Open New Session dialog" },
          { keys: ["Ctrl", "Shift", "L"], description: "Open Local Terminal tab directly" },
          { keys: ["Ctrl", "Shift", "N"], description: "Create New Access Profile" },
          { keys: ["Ctrl", "Shift", "W"], description: "Close active tab" },
          { keys: ["Ctrl", "Tab"], description: "Switch to next tab (or Ctrl+PgDn)" },
          { keys: ["Ctrl", "Shift", "Tab"], description: "Switch to previous tab (or Ctrl+PgUp)" },
          { keys: ["Ctrl", "1..9"], description: "Jump directly to tab 1..8 (9 = last tab)" },
        ],
      },
      {
        title: "Split & Panels",
        items: [
          { keys: ["Ctrl", "\\"], description: "Toggle Split Compare Mode" },
          { keys: ["Ctrl", "Shift", "O"], description: "Switch Split orientation (Vertical / Horizontal)" },
          { keys: ["Ctrl", "B"], description: "Toggle left Sidebar" },
          { keys: ["Ctrl", "Shift", "P"], description: "Focus Sidebar Profile search & list" },
          { keys: ["Ctrl", "F"], description: "Toggle Search in Terminal panel" },
          { keys: ["Ctrl", "Shift", "R"], description: "Toggle Command Recommendations panel" },
          { keys: ["Ctrl", "Shift", "M"], description: "Toggle Snippet / Macro Library panel" },
        ],
      },
      {
        title: "Terminal & Forms",
        items: [
          { keys: ["Ctrl", "Shift", "C"], description: "Copy selected terminal text" },
          { keys: ["Ctrl", "Shift", "V"], description: "Paste clipboard text into terminal" },
          { keys: ["Ctrl", "=", "/", "-", "/", "0"], description: "Zoom In / Zoom Out / Reset font size" },
          { keys: ["Ctrl", "S"], description: "Save inside Settings, Profile, or Snippet forms" },
          { keys: ["Alt", "1..5"], description: "Switch protocol tab in New Session dialog" },
        ],
      },
      {
        title: "FTP Browser",
        items: [
          { keys: ["Tab"], description: "Switch focus between Local & Remote pane" },
          { keys: ["↑", "↓"], description: "Select previous / next file or folder" },
          { keys: ["Enter"], description: "Open selected folder" },
          { keys: ["Backspace"], description: "Go to parent directory" },
          { keys: ["Delete"], description: "Delete selected file / folder" },
          { keys: ["Ctrl", "C", "/", "V"], description: "Copy / Paste (transfer between panes)" },
          { keys: ["F5"], description: "Refresh active pane (or Ctrl+R)" },
        ],
      },
    ];
  }

  return [
    {
      title: "Umum & Navigasi",
      items: [
        { keys: ["Esc"], description: "Tutup / kembali dari modal, config, popover, atau panel" },
        { keys: ["Ctrl", ","], description: "Buka Pengaturan Aplikasi (Config)" },
        { keys: ["Ctrl", "K"], description: "Buka Command Palette" },
        { keys: ["Ctrl", "/"], description: "Buka / tutup daftar Pintasan Keyboard (atau F1)" },
        { keys: ["F11"], description: "Toggle layar penuh (Fullscreen)" },
        { keys: ["Ctrl", "L"], description: "Kunci aplikasi (jika App Lock aktif)" },
      ],
    },
    {
      title: "Tab & Sesi",
      items: [
        { keys: ["Ctrl", "Shift", "T"], description: "Buka dialog Sesi Baru" },
        { keys: ["Ctrl", "Shift", "L"], description: "Buka langsung tab Terminal Lokal" },
        { keys: ["Ctrl", "Shift", "N"], description: "Tambah Profil Koneksi Baru" },
        { keys: ["Ctrl", "Shift", "W"], description: "Tutup tab aktif" },
        { keys: ["Ctrl", "Tab"], description: "Pindah ke tab berikutnya (atau Ctrl+PgDn)" },
        { keys: ["Ctrl", "Shift", "Tab"], description: "Pindah ke tab sebelumnya (atau Ctrl+PgUp)" },
        { keys: ["Ctrl", "1..9"], description: "Lompat ke tab 1..8 (9 = tab terakhir)" },
      ],
    },
    {
      title: "Split & Panel",
      items: [
        { keys: ["Ctrl", "\\"], description: "Toggle Split Compare Mode" },
        { keys: ["Ctrl", "Shift", "O"], description: "Ubah arah Split (Vertikal / Horizontal)" },
        { keys: ["Ctrl", "B"], description: "Buka / tutup Sidebar kiri" },
        { keys: ["Ctrl", "Shift", "P"], description: "Fokus ke pencarian & navigasi Profil di Sidebar" },
        { keys: ["Ctrl", "F"], description: "Buka / tutup panel Cari di Terminal" },
        { keys: ["Ctrl", "Shift", "R"], description: "Buka / tutup panel Rekomendasi Command" },
        { keys: ["Ctrl", "Shift", "M"], description: "Buka / tutup panel Snippet / Macro Library" },
      ],
    },
    {
      title: "Terminal & Form",
      items: [
        { keys: ["Ctrl", "Shift", "C"], description: "Salin teks terseleksi di terminal" },
        { keys: ["Ctrl", "Shift", "V"], description: "Tempel teks dari clipboard ke terminal" },
        { keys: ["Ctrl", "=", "/", "-", "/", "0"], description: "Perbesar / Perkecil / Reset ukuran font terminal" },
        { keys: ["Ctrl", "S"], description: "Simpan perubahan di form Config, Profil, atau Snippet" },
        { keys: ["Alt", "1..5"], description: "Pindah tab protokol di dialog Sesi Baru" },
      ],
    },
    {
      title: "FTP Browser",
      items: [
        { keys: ["Tab"], description: "Pindah fokus antara panel Lokal & Remote" },
        { keys: ["↑", "↓"], description: "Pilih file / folder atas atau bawah" },
        { keys: ["Enter"], description: "Masuk ke folder terpilih" },
        { keys: ["Backspace"], description: "Naik ke folder induk" },
        { keys: ["Delete"], description: "Hapus file / folder terpilih" },
        { keys: ["Ctrl", "C", "/", "V"], description: "Salin / Tempel (transfer antar panel)" },
        { keys: ["F5"], description: "Refresh panel aktif (atau Ctrl+R)" },
      ],
    },
  ];
}
