import { useState, useEffect, useRef } from "react";
import { Settings, X, Palette, Type, RefreshCw, HardDrive, ShieldCheck, Check, Globe, Sun, Moon, Monitor, Sparkles, Lock, KeyRound, Trash2, CloudUpload, Link2 } from "lucide-react";
import { useTranslation, type Language } from "../lib/i18n";
import { useTheme, type ThemeMode } from "../lib/theme";
import { persistSetting, SETTING_KEYS } from "../lib/settingsStore";
import { checkForAppUpdates } from "./UpdateDialog";
import {
  getAppLockStatus,
  setAppLockPassword,
  disableAppLock,
  ncmGetConfig,
  ncmSaveConfig,
  ncmDeleteToken,
  ncmAutoMatchProfiles,
} from "../lib/ipc";
import type { NcmAutoMatchItem } from "../lib/types";
import type { Update } from "@tauri-apps/plugin-updater";

export interface AppSettings {
  theme: string;
  fontSize: number;
  fontFamily: string;
  scrollback: number;
  autoReconnect: boolean;
  enableLogging: boolean;
  cliHighlight?: boolean;
}

interface SettingsDialogProps {
  initialSettings: AppSettings;
  onSave: (settings: AppSettings) => void;
  onCancel: () => void;
  onShowUpdate?: (update: Update) => void;
  onAppLockChanged?: (enabled: boolean) => void;
  onProfilesUpdated?: () => void;
}

const FONT_PRESETS = [
  "JetBrains Mono",
  "Fira Code",
  "Cascadia Code",
  "Consolas",
  "monospace",
];

const THEME_OPTIONS = [
  { id: "termius", name: "Termius Dark (Default)", desc: "Sorotan otomatis IP, Interface & Status" },
  { id: "tokyoNight", name: "Tokyo Night", desc: "Biru gelap dengan aksen neon segar" },
  { id: "catppuccin", name: "Catppuccin Macchiato", desc: "Tema pastel gelap yang lembut" },
  { id: "oneDark", name: "One Dark Pro", desc: "Tema klasik VS Code / Atom" },
  { id: "dracula", name: "Dracula", desc: "Tema gelap ungu kontras tinggi" },
  { id: "monokai", name: "Monokai", desc: "Sorotan kuning & magenta terang" },
  { id: "solarized", name: "Solarized Dark", desc: "Tema cyan teal bernuansa lembut" },
  { id: "dark", name: "Default Dark", desc: "Tema abu-abu gelap minimalis" },
  { id: "light", name: "Default Light", desc: "Tema terang bersih" },
];

const THEME_MODES: { id: ThemeMode; icon: typeof Sun }[] = [
  { id: "light", icon: Sun },
  { id: "dark", icon: Moon },
  { id: "system", icon: Monitor },
];

export function SettingsDialog({ initialSettings, onSave, onCancel, onShowUpdate, onAppLockChanged, onProfilesUpdated }: SettingsDialogProps) {
  const { t, language, setLanguage } = useTranslation();
  const { mode: themeMode, setMode: setThemeMode } = useTheme();

  const [theme, setTheme] = useState("termius");
  const [fontSize, setFontSize] = useState(14);
  const [fontFamily, setFontFamily] = useState("monospace");
  const [scrollback, setScrollback] = useState(5000);
  const [autoReconnect, setAutoReconnect] = useState(false);
  const [enableLogging, setEnableLogging] = useState(false);
  const [cliHighlight, setCliHighlight] = useState(true);

  const [draftLanguage, setDraftLanguage] = useState<Language>(language);
  const [draftThemeMode, setDraftThemeMode] = useState<ThemeMode>(themeMode);

  const initialThemeModeRef = useRef<ThemeMode>(themeMode);
  const initialLanguageRef = useRef<Language>(language);
  const isSavedRef = useRef<boolean>(false);
  const formRef = useRef<HTMLFormElement>(null);

  const handleSelectThemeMode = (mode: ThemeMode) => {
    setDraftThemeMode(mode);
    setThemeMode(mode); // LIVE PREVIEW INSTAN DI UI!
  };

  const handleCancel = () => {
    if (!isSavedRef.current) {
      // Rollback ke mode tema & bahasa awal sebelum modal dibuka jika tidak diklik Save!
      setThemeMode(initialThemeModeRef.current);
      setLanguage(initialLanguageRef.current);
    }
    onCancel();
  };

  useEffect(() => {
    return () => {
      if (!isSavedRef.current) {
        setThemeMode(initialThemeModeRef.current);
        setLanguage(initialLanguageRef.current);
      }
    };
  }, []);

  const [initialValues, setInitialValues] = useState<{
    theme: string;
    fontSize: number;
    fontFamily: string;
    scrollback: number;
    autoReconnect: boolean;
    enableLogging: boolean;
    cliHighlight: boolean;
    themeMode: ThemeMode;
    language: Language;
  } | null>(null);

  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateMsg, setUpdateMsg] = useState<string | null>(null);

  // States App Lock (D-35)
  const [appLockEnabled, setAppLockEnabled] = useState(false);
  const [lockFormMode, setLockFormMode] = useState<"none" | "set" | "change" | "disable">("none");
  const [currentLockPwd, setCurrentLockPwd] = useState("");
  const [newLockPwd, setNewLockPwd] = useState("");
  const [confirmLockPwd, setConfirmLockPwd] = useState("");
  const [lockMsg, setLockMsg] = useState<{ type: "ok" | "err"; text: string } | null>(null);
  const [lockBusy, setLockBusy] = useState(false);

  // States NCM Sync (Fase 19, D-37..D-40)
  const [ncmUrl, setNcmUrl] = useState("");
  const [ncmTokenInput, setNcmTokenInput] = useState("");
  const [ncmHasToken, setNcmHasToken] = useState(false);
  const [ncmStrictMode, setNcmStrictMode] = useState(true);
  const [initialNcmConfig, setInitialNcmConfig] = useState<{ url: string; strictMode: boolean } | null>(null);
  const [ncmBusy, setNcmBusy] = useState(false);
  const [ncmMsg, setNcmMsg] = useState<{ type: "info" | "ok" | "err"; text: string } | null>(null);
  const [ncmMatchItems, setNcmMatchItems] = useState<NcmAutoMatchItem[] | null>(null);
  const ncmFeedbackRef = useRef<HTMLDivElement | null>(null);

  const formatErr = (err: unknown) =>
    typeof err === "string"
      ? err
      : err instanceof Error
        ? err.message
        : JSON.stringify(err);

  useEffect(() => {
    getAppLockStatus()
      .then((enabled) => setAppLockEnabled(enabled))
      .catch(console.error);
    ncmGetConfig()
      .then((cfg) => {
        setNcmUrl(cfg.url);
        setNcmHasToken(cfg.has_token);
        setNcmStrictMode(cfg.strict_mode);
        setInitialNcmConfig({ url: cfg.url, strictMode: cfg.strict_mode });
      })
      .catch(console.error);
  }, []);

  useEffect(() => {
    if (ncmMsg || ncmMatchItems) {
      requestAnimationFrame(() => {
        ncmFeedbackRef.current?.scrollIntoView({ behavior: "smooth", block: "end" });
      });
    }
  }, [ncmMsg, ncmMatchItems]);

  const handleSaveNcmConfig = async () => {
    setNcmMsg({ type: "info", text: "Menyimpan konfigurasi NCM..." });
    setNcmBusy(true);
    try {
      await ncmSaveConfig(ncmUrl, ncmTokenInput || undefined, ncmStrictMode);
      const updated = await ncmGetConfig();
      setNcmUrl(updated.url);
      setNcmHasToken(updated.has_token);
      setNcmStrictMode(updated.strict_mode);
      setInitialNcmConfig({ url: updated.url, strictMode: updated.strict_mode });
      setNcmTokenInput("");
      setNcmMsg({ type: "ok", text: "Konfigurasi NCM & token tersimpan aman." });
    } catch (err) {
      setNcmMsg({ type: "err", text: formatErr(err) });
    } finally {
      setNcmBusy(false);
    }
  };

  const handleDeleteNcmToken = async () => {
    setNcmMsg(null);
    setNcmBusy(true);
    try {
      await ncmDeleteToken();
      setNcmHasToken(false);
      setNcmTokenInput("");
      setNcmMsg({ type: "ok", text: "API Token NCM dihapus dari Keyring." });
    } catch (err) {
      setNcmMsg({ type: "err", text: formatErr(err) });
    } finally {
      setNcmBusy(false);
    }
  };

  const handleTestAndMatchNcm = async () => {
    const cleanInputUrl = ncmUrl.trim();
    if (!cleanInputUrl) {
      setNcmMatchItems(null);
      setNcmMsg({
        type: "err",
        text: "Masukkan URL atau IP server NCM terlebih dahulu (contoh: http://127.0.0.1:8765).",
      });
      return;
    }

    setNcmMsg({ type: "info", text: `Menghubungkan ke ${cleanInputUrl} & mencocokkan profil...` });
    setNcmBusy(true);
    try {
      const items = await ncmAutoMatchProfiles(
        false,
        cleanInputUrl,
        ncmTokenInput || undefined,
      );
      setNcmMatchItems(items);
      const matchedCount = items.filter((i) => i.status === "matched").length;
      setNcmMsg({
        type: "ok",
        text: `Koneksi ke NCM berhasil! ${matchedCount} profil cocok IP-nya.`,
      });
    } catch (err) {
      setNcmMatchItems(null);
      setNcmMsg({ type: "err", text: formatErr(err) });
    } finally {
      setNcmBusy(false);
    }
  };

  const handleApplyNcmMatch = async () => {
    setNcmMsg({ type: "info", text: "Menyimpan konfigurasi & menerapkan mapping profil..." });
    setNcmBusy(true);
    try {
      await ncmSaveConfig(ncmUrl, ncmTokenInput || undefined, ncmStrictMode);
      const items = await ncmAutoMatchProfiles(true, ncmUrl || undefined, ncmTokenInput || undefined);
      setNcmMatchItems(items);
      const updated = await ncmGetConfig();
      setNcmUrl(updated.url);
      setNcmHasToken(updated.has_token);
      setNcmStrictMode(updated.strict_mode);
      setInitialNcmConfig({ url: updated.url, strictMode: updated.strict_mode });
      setNcmTokenInput("");
      const matchedCount = items.filter((i) => i.status === "matched").length;
      setNcmMsg({
        type: "ok",
        text: `Mapping diterapkan untuk ${matchedCount} profil terhubung NCM.`,
      });
      onProfilesUpdated?.();
    } catch (err) {
      setNcmMsg({ type: "err", text: formatErr(err) });
    } finally {
      setNcmBusy(false);
    }
  };

  const resetLockForm = () => {
    setLockFormMode("none");
    setCurrentLockPwd("");
    setNewLockPwd("");
    setConfirmLockPwd("");
  };

  const handleSaveAppLock = async () => {
    setLockMsg(null);
    if (!newLockPwd.trim()) {
      setLockMsg({ type: "err", text: "Password baru tidak boleh kosong." });
      return;
    }
    if (newLockPwd !== confirmLockPwd) {
      setLockMsg({ type: "err", text: "Konfirmasi password baru tidak cocok." });
      return;
    }
    setLockBusy(true);
    try {
      await setAppLockPassword(
        newLockPwd,
        lockFormMode === "change" ? currentLockPwd : undefined,
      );
      setAppLockEnabled(true);
      onAppLockChanged?.(true);
      resetLockForm();
      setLockMsg({ type: "ok", text: "Password aplikasi berhasil disimpan!" });
    } catch (err) {
      setLockMsg({ type: "err", text: typeof err === "string" ? err : String(err) });
    } finally {
      setLockBusy(false);
    }
  };

  const handleDisableAppLock = async () => {
    setLockMsg(null);
    if (!currentLockPwd) {
      setLockMsg({ type: "err", text: "Masukkan password saat ini untuk menonaktifkan." });
      return;
    }
    setLockBusy(true);
    try {
      await disableAppLock(currentLockPwd);
      setAppLockEnabled(false);
      onAppLockChanged?.(false);
      resetLockForm();
      setLockMsg({ type: "ok", text: "Password aplikasi berhasil dihapus." });
    } catch (err) {
      setLockMsg({ type: "err", text: typeof err === "string" ? err : String(err) });
    } finally {
      setLockBusy(false);
    }
  };

  useEffect(() => {
    const curTheme = initialSettings.theme || "termius";
    const curFontSize = initialSettings.fontSize || 14;
    const curFontFamily = initialSettings.fontFamily || "monospace";
    const curScrollback = initialSettings.scrollback || 5000;
    const curAutoReconnect = initialSettings.autoReconnect || false;
    const curEnableLogging = initialSettings.enableLogging || false;
    const curCliHighlight = initialSettings.cliHighlight !== false;

    setTheme(curTheme);
    setFontSize(curFontSize);
    setFontFamily(curFontFamily);
    setScrollback(curScrollback);
    setAutoReconnect(curAutoReconnect);
    setEnableLogging(curEnableLogging);
    setCliHighlight(curCliHighlight);

    setInitialValues({
      theme: curTheme,
      fontSize: curFontSize,
      fontFamily: curFontFamily,
      scrollback: curScrollback,
      autoReconnect: curAutoReconnect,
      enableLogging: curEnableLogging,
      cliHighlight: curCliHighlight,
      themeMode: initialThemeModeRef.current,
      language: initialLanguageRef.current,
    });
  }, [initialSettings]);

  const hasNcmChanges =
    initialNcmConfig !== null &&
    (ncmUrl.trim() !== initialNcmConfig.url ||
      ncmTokenInput.trim().length > 0 ||
      ncmStrictMode !== initialNcmConfig.strictMode);

  const hasChanges =
    hasNcmChanges ||
    (initialValues !== null &&
      (theme !== initialValues.theme ||
        fontSize !== initialValues.fontSize ||
        fontFamily !== initialValues.fontFamily ||
        scrollback !== initialValues.scrollback ||
        autoReconnect !== initialValues.autoReconnect ||
        enableLogging !== initialValues.enableLogging ||
        cliHighlight !== initialValues.cliHighlight ||
        draftThemeMode !== initialValues.themeMode ||
        draftLanguage !== initialValues.language));

  const lockFormModeRef = useRef(lockFormMode);
  lockFormModeRef.current = lockFormMode;
  const hasChangesRef = useRef(hasChanges);
  hasChangesRef.current = hasChanges;
  const ncmBusyRef = useRef(ncmBusy);
  ncmBusyRef.current = ncmBusy;
  const handleCancelRef = useRef(handleCancel);
  handleCancelRef.current = handleCancel;

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        if (lockFormModeRef.current !== "none") {
          resetLockForm();
        } else {
          handleCancelRef.current();
        }
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "s") {
        e.preventDefault();
        e.stopPropagation();
        if (hasChangesRef.current && !ncmBusyRef.current) {
          formRef.current?.requestSubmit();
        }
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.altKey && (e.key === "," || e.code === "Comma")) {
        e.preventDefault();
        e.stopPropagation();
        handleCancelRef.current();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const handleManualCheckUpdate = async () => {
    setCheckingUpdate(true);
    setUpdateMsg(null);
    try {
      const u = await checkForAppUpdates();
      if (u) {
        handleCancel();
        onShowUpdate?.(u);
      } else {
        setUpdateMsg(t.noUpdateAvailable);
      }
    } catch {
      setUpdateMsg(t.updateError);
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (hasNcmChanges) {
      setNcmMsg(null);
      setNcmBusy(true);
      try {
        await ncmSaveConfig(ncmUrl, ncmTokenInput || undefined, ncmStrictMode);
        const updated = await ncmGetConfig();
        setNcmUrl(updated.url);
        setNcmHasToken(updated.has_token);
        setNcmStrictMode(updated.strict_mode);
        setInitialNcmConfig({ url: updated.url, strictMode: updated.strict_mode });
        setNcmTokenInput("");
      } catch (err) {
        setNcmMsg({ type: "err", text: typeof err === "string" ? err : String(err) });
        setNcmBusy(false);
        return;
      } finally {
        setNcmBusy(false);
      }
    }

    isSavedRef.current = true; // Tandai bahwa user menyetujui & menyimpan pengaturan
    setThemeMode(draftThemeMode);
    setLanguage(draftLanguage);

    const settings: AppSettings = {
      theme,
      fontSize,
      fontFamily,
      scrollback,
      autoReconnect,
      enableLogging,
      cliHighlight,
    };
    persistSetting(
      SETTING_KEYS.UI_SETTINGS.sqlite,
      SETTING_KEYS.UI_SETTINGS.local,
      JSON.stringify(settings),
    );
    onSave(settings);
  };

  return (
    <div className="profile-form-overlay" onClick={handleCancel}>
      <form
        ref={formRef}
        className="settings-modal-card"
        onSubmit={handleSubmit}
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header Modal */}
        <div className="settings-modal-header">
          <div className="settings-modal-title-group">
            <div className="settings-icon-badge">
              <Settings size={18} />
            </div>
            <div>
              <h2 className="settings-modal-title">{t.settingsTitle}</h2>
              <p className="settings-modal-subtitle">{t.settingsSubtitle}</p>
            </div>
          </div>
          <button
            type="button"
            className="settings-close-btn"
            onClick={handleCancel}
            title={`${t.close} (Esc)`}
          >
            <X size={16} />
          </button>
        </div>

        {/* Body Modal (Scrollable) */}
        <div className="settings-modal-body">
          {/* Seksi Bahasa / Language */}
          <div className="settings-section">
            <div className="settings-section-title">
              <Globe size={15} />
              <span>{t.languageSection}</span>
            </div>

            <div className="settings-field">
              <label htmlFor="setting-language">{t.languageLabel}</label>
              <select
                id="setting-language"
                className="settings-select-input"
                value={draftLanguage}
                onChange={(e) => setDraftLanguage(e.target.value as Language)}
              >
                <option value="en">English (US) — Default</option>
                <option value="id">Bahasa Indonesia</option>
              </select>
            </div>
          </div>

          {/* Seksi 1: Tema & Tampilan */}
          <div className="settings-section">
            <div className="settings-section-title">
              <Palette size={15} />
              <span>{t.appearanceSection}</span>
            </div>

            {/* Mode terang/gelap UI aplikasi — terpisah dari tema warna terminal (D-35) */}
            <div className="settings-field">
              <label>{t.appThemeLabel}</label>
              <div className="theme-mode-segmented" role="group" aria-label={t.appThemeLabel}>
                {THEME_MODES.map(({ id, icon: Icon }) => (
                  <button
                    key={id}
                    type="button"
                    className={`theme-mode-btn ${draftThemeMode === id ? "active" : ""}`}
                    onClick={() => handleSelectThemeMode(id)}
                    aria-pressed={draftThemeMode === id}
                  >
                    <Icon size={14} />
                    <span>
                      {id === "light" ? t.modeLight : id === "dark" ? t.modeDark : t.modeSystem}
                    </span>
                  </button>
                ))}
              </div>
              <span className="settings-field-hint">
                {draftThemeMode === "system" ? t.modeSystemHint : t.appThemeHint}
              </span>
            </div>

            <div className="settings-field">
              <label htmlFor="setting-theme">{t.themeLabel}</label>
              <select
                id="setting-theme"
                className="settings-select-input"
                value={theme}
                onChange={(e) => setTheme(e.target.value)}
              >
                {THEME_OPTIONS.map((tItem) => (
                  <option key={tItem.id} value={tItem.id}>
                    {tItem.name} — {tItem.desc}
                  </option>
                ))}
              </select>
            </div>

            <div className="settings-grid-2">
              <div className="settings-field">
                <label htmlFor="setting-font-size">{t.fontSizeLabel}</label>
                <div className="settings-number-input-wrap">
                  <input
                    id="setting-font-size"
                    type="number"
                    min={10}
                    max={32}
                    className="settings-text-input"
                    value={fontSize}
                    onChange={(e) => setFontSize(Number(e.target.value))}
                    required
                  />
                  <span className="settings-input-unit">px</span>
                </div>
              </div>

              <div className="settings-field">
                <label htmlFor="setting-font-family">{t.fontFamilyLabel}</label>
                <input
                  id="setting-font-family"
                  type="text"
                  className="settings-text-input"
                  value={fontFamily}
                  onChange={(e) => setFontFamily(e.target.value)}
                  placeholder="monospace"
                  required
                />
              </div>
            </div>

            {/* Quick Font Presets */}
            <div className="font-preset-wrap">
              <span className="font-preset-label">{t.fontPresetsLabel}</span>
              <div className="font-preset-chips">
                {FONT_PRESETS.map((f) => (
                  <button
                    key={f}
                    type="button"
                    className={`font-chip ${fontFamily === f ? "active" : ""}`}
                    onClick={() => setFontFamily(f)}
                  >
                    {fontFamily === f && <Check size={12} style={{ marginRight: 3 }} />}
                    {f}
                  </button>
                ))}
              </div>
            </div>

            <div className="settings-toggle-row" style={{ marginTop: 12 }}>
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <Sparkles size={15} />
                  <span>{t.cliHighlightTitle}</span>
                </div>
                <div className="settings-toggle-desc">{t.cliHighlightDesc}</div>
              </div>
              <label className="toggle-switch">
                <input
                  type="checkbox"
                  checked={cliHighlight}
                  onChange={(e) => setCliHighlight(e.target.checked)}
                />
                <span className="toggle-slider" />
              </label>
            </div>
          </div>

          {/* Seksi 2: Terminal & Scrollback */}
          <div className="settings-section">
            <div className="settings-section-title">
              <Type size={15} />
              <span>{t.memoryLogSection}</span>
            </div>

            <div className="settings-field">
              <label htmlFor="setting-scrollback">{t.scrollbackLabel}</label>
              <div className="settings-number-input-wrap">
                <input
                  id="setting-scrollback"
                  type="number"
                  min={100}
                  max={100000}
                  step={100}
                  className="settings-text-input"
                  value={scrollback}
                  onChange={(e) => setScrollback(Number(e.target.value))}
                  required
                />
                <span className="settings-input-unit">lines</span>
              </div>
              <span className="settings-field-hint">{t.scrollbackHint}</span>
            </div>

            <div className="settings-toggle-row">
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <HardDrive size={15} />
                  <span>{t.sessionLoggingTitle}</span>
                </div>
                <div className="settings-toggle-desc">{t.sessionLoggingDesc}</div>
              </div>
              <label className="toggle-switch">
                <input
                  type="checkbox"
                  checked={enableLogging}
                  onChange={(e) => setEnableLogging(e.target.checked)}
                />
                <span className="toggle-slider" />
              </label>
            </div>
          </div>

          {/* Seksi 3: Opsi Koneksi */}
          <div className="settings-section">
            <div className="settings-section-title">
              <ShieldCheck size={15} />
              <span>{t.connectionSection}</span>
            </div>

            <div className="settings-toggle-row">
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <RefreshCw size={15} />
                  <span>{t.autoReconnectTitle}</span>
                </div>
                <div className="settings-toggle-desc">{t.autoReconnectDesc}</div>
              </div>
              <label className="toggle-switch">
                <input
                  type="checkbox"
                  checked={autoReconnect}
                  onChange={(e) => setAutoReconnect(e.target.checked)}
                />
                <span className="toggle-slider" />
              </label>
            </div>
          </div>

          {/* Seksi Keamanan Aplikasi / App Lock (D-35) */}
          <div className="settings-section">
            <div className="settings-section-title">
              <Lock size={15} />
              <span>{t.securitySection}</span>
            </div>

            <div className="settings-toggle-row">
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <KeyRound size={15} />
                  <span>{t.appLockTitle}</span>
                  <span
                    style={{
                      fontSize: "11px",
                      padding: "2px 8px",
                      borderRadius: "999px",
                      fontWeight: 600,
                      background: appLockEnabled ? "var(--ok-soft)" : "var(--bg-surface-2)",
                      color: appLockEnabled ? "var(--ok)" : "var(--text-muted)",
                      border: appLockEnabled ? "1px solid var(--ok-ring)" : "1px solid var(--border)",
                    }}
                  >
                    {appLockEnabled ? `🔒 ${t.appLockActiveBadge}` : t.appLockInactiveBadge}
                  </span>
                </div>
                <div className="settings-toggle-desc">{t.appLockDesc}</div>
              </div>

              <div style={{ display: "flex", gap: "6px", flexShrink: 0 }}>
                {!appLockEnabled ? (
                  <button
                    type="button"
                    className="settings-cancel-btn"
                    style={{ height: 32, padding: "0 12px", display: "inline-flex", alignItems: "center", gap: 6, color: "var(--accent)", borderColor: "var(--accent)" }}
                    onClick={() => {
                      setLockMsg(null);
                      setLockFormMode(lockFormMode === "set" ? "none" : "set");
                    }}
                  >
                    <Lock size={13} />
                    {t.appLockEnableBtn}
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      className="settings-cancel-btn"
                      style={{ height: 32, padding: "0 10px", display: "inline-flex", alignItems: "center", gap: 5 }}
                      onClick={() => {
                        setLockMsg(null);
                        setLockFormMode(lockFormMode === "change" ? "none" : "change");
                      }}
                    >
                      <KeyRound size={13} />
                      {t.appLockChangeBtn}
                    </button>
                    <button
                      type="button"
                      className="settings-cancel-btn"
                      style={{ height: 32, padding: "0 10px", display: "inline-flex", alignItems: "center", gap: 5, color: "var(--err)" }}
                      onClick={() => {
                        setLockMsg(null);
                        setLockFormMode(lockFormMode === "disable" ? "none" : "disable");
                      }}
                    >
                      <Trash2 size={13} />
                      {t.appLockDisableBtn}
                    </button>
                  </>
                )}
              </div>
            </div>

            {lockFormMode !== "none" && (
              <div
                style={{
                  marginTop: "12px",
                  padding: "12px",
                  borderRadius: "8px",
                  background: "var(--bg-surface-2)",
                  border: "1px solid var(--border-strong)",
                  display: "flex",
                  flexDirection: "column",
                  gap: "10px",
                }}
              >
                {(lockFormMode === "change" || lockFormMode === "disable") && (
                  <div className="settings-field">
                    <label>{t.appLockCurrentPwd}</label>
                    <input
                      type="password"
                      className="settings-text-input"
                      value={currentLockPwd}
                      onChange={(e) => setCurrentLockPwd(e.target.value)}
                      placeholder="••••••••"
                    />
                  </div>
                )}

                {(lockFormMode === "set" || lockFormMode === "change") && (
                  <div className="settings-grid-2">
                    <div className="settings-field">
                      <label>{t.appLockNewPwd}</label>
                      <input
                        type="password"
                        className="settings-text-input"
                        value={newLockPwd}
                        onChange={(e) => setNewLockPwd(e.target.value)}
                        placeholder="••••••••"
                      />
                    </div>
                    <div className="settings-field">
                      <label>{t.appLockConfirmPwd}</label>
                      <input
                        type="password"
                        className="settings-text-input"
                        value={confirmLockPwd}
                        onChange={(e) => setConfirmLockPwd(e.target.value)}
                        placeholder="••••••••"
                      />
                    </div>
                  </div>
                )}

                <div style={{ display: "flex", justifyContent: "flex-end", gap: "8px" }}>
                  <button
                    type="button"
                    className="settings-cancel-btn"
                    style={{ height: 30, padding: "0 12px" }}
                    onClick={resetLockForm}
                    disabled={lockBusy}
                  >
                    {t.cancel}
                  </button>
                  {lockFormMode === "disable" ? (
                    <button
                      type="button"
                      className="settings-save-btn"
                      style={{ height: 30, padding: "0 14px", background: "var(--err)" }}
                      onClick={handleDisableAppLock}
                      disabled={lockBusy || !currentLockPwd}
                    >
                      {t.appLockDisableBtn}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="settings-save-btn"
                      style={{ height: 30, padding: "0 14px" }}
                      onClick={handleSaveAppLock}
                      disabled={lockBusy || !newLockPwd || !confirmLockPwd}
                    >
                      {t.appLockSaveBtn}
                    </button>
                  )}
                </div>
              </div>
            )}

            {lockMsg && (
              <div
                style={{
                  marginTop: "8px",
                  fontSize: "12px",
                  color: lockMsg.type === "ok" ? "var(--ok)" : "var(--err)",
                }}
              >
                {lockMsg.text}
              </div>
            )}
          </div>

          {/* Seksi 4: Pembaharuan Aplikasi */}
          <div className="settings-section">
            <div className="settings-section-title">
              <Sparkles size={15} />
              <span>{t.updateTitle}</span>
            </div>

            <div className="settings-toggle-row">
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <span>Terminalku v0.1.0</span>
                </div>
                <div className="settings-toggle-desc">
                  {updateMsg || t.checkUpdateBtn}
                </div>
              </div>
              <button
                type="button"
                className="settings-cancel-btn"
                style={{ height: 32, padding: "0 12px", display: "inline-flex", alignItems: "center", gap: 6 }}
                onClick={handleManualCheckUpdate}
                disabled={checkingUpdate}
              >
                <RefreshCw size={13} className={checkingUpdate ? "spin-icon" : ""} />
                {checkingUpdate ? t.checkingUpdate : t.checkUpdateBtn}
              </button>
            </div>
          </div>

          {/* Seksi 5: NCM Sync (Fase 19, D-37..D-40) */}
          <div className="settings-section">
            <div className="settings-section-title">
              <CloudUpload size={15} />
              <span>{t.ncmSection}</span>
              <span
                style={{
                  marginLeft: "auto",
                  fontSize: "11px",
                  padding: "2px 8px",
                  borderRadius: "999px",
                  fontWeight: 600,
                  background: ncmHasToken ? "var(--ok-soft)" : "var(--bg-surface-2)",
                  color: ncmHasToken ? "var(--ok)" : "var(--text-muted)",
                  border: ncmHasToken ? "1px solid var(--ok-ring)" : "1px solid var(--border)",
                }}
              >
                {ncmHasToken ? `🔑 ${t.ncmTokenStoredBadge}` : t.ncmTokenMissingBadge}
              </span>
            </div>

            <div className="settings-field">
              <label htmlFor="setting-ncm-url">{t.ncmUrlLabel}</label>
              <input
                id="setting-ncm-url"
                type="text"
                className="settings-text-input"
                value={ncmUrl}
                onChange={(e) => setNcmUrl(e.target.value)}
                placeholder="http://127.0.0.1:8765 atau 192.168.1.10:8765"
              />
            </div>

            <div className="settings-field" style={{ marginTop: 10 }}>
              <label htmlFor="setting-ncm-token">{t.ncmTokenLabel}</label>
              <input
                id="setting-ncm-token"
                type="password"
                className="settings-text-input"
                value={ncmTokenInput}
                onChange={(e) => setNcmTokenInput(e.target.value)}
                placeholder={
                  ncmHasToken
                    ? "•••••••• (kosongkan jika tidak ingin mengganti token)"
                    : "nad_..."
                }
              />
            </div>

            <div className="settings-toggle-row" style={{ marginTop: 10 }}>
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <ShieldCheck size={15} />
                  <span>{t.ncmStrictTitle}</span>
                </div>
                <div className="settings-toggle-desc">{t.ncmStrictDesc}</div>
              </div>
              <label className="toggle-switch">
                <input
                  type="checkbox"
                  checked={ncmStrictMode}
                  onChange={(e) => setNcmStrictMode(e.target.checked)}
                />
                <span className="toggle-slider" />
              </label>
            </div>

            <div style={{ display: "flex", flexWrap: "wrap", gap: 8, marginTop: 12 }}>
              <button
                type="button"
                className="settings-save-btn"
                style={{ height: 32, padding: "0 12px" }}
                onClick={handleSaveNcmConfig}
                disabled={ncmBusy}
              >
                {t.ncmSaveBtn}
              </button>
              <button
                type="button"
                className="settings-cancel-btn"
                style={{ height: 32, padding: "0 12px", display: "inline-flex", alignItems: "center", gap: 6, color: "var(--accent)", borderColor: "var(--accent)" }}
                onClick={handleTestAndMatchNcm}
                disabled={ncmBusy}
              >
                {ncmBusy ? <RefreshCw size={13} className="spin-icon" /> : <Link2 size={13} />}
                {ncmBusy ? "Menghubungkan..." : t.ncmTestMatchBtn}
              </button>
              {ncmHasToken && (
                <button
                  type="button"
                  className="settings-cancel-btn"
                  style={{ height: 32, padding: "0 10px", display: "inline-flex", alignItems: "center", gap: 5, color: "var(--err)" }}
                  onClick={handleDeleteNcmToken}
                  disabled={ncmBusy}
                >
                  <Trash2 size={13} />
                  {t.ncmDeleteTokenBtn}
                </button>
              )}
            </div>

            <div ref={ncmFeedbackRef}>
              {ncmMsg && (
                <div
                  className={
                    ncmMsg.type === "ok"
                      ? "ncm-banner-ok"
                      : ncmMsg.type === "info"
                        ? "ncm-banner-info"
                        : "ncm-banner-err"
                  }
                  style={{ marginTop: 10 }}
                >
                  <span>{ncmMsg.text}</span>
                </div>
              )}

              {ncmMatchItems && (
              <div className="ncm-match-wrap">
                <div className="ncm-match-table-scroll">
                  <table className="ncm-match-table">
                    <thead>
                      <tr>
                        <th>Profil</th>
                        <th>Host IP</th>
                        <th>Target NCM</th>
                        <th>Status</th>
                      </tr>
                    </thead>
                    <tbody>
                      {ncmMatchItems.map((it) => (
                        <tr key={it.profile_id}>
                          <td>
                            <div style={{ fontWeight: 600 }}>{it.profile_name}</div>
                            {it.group_path && (
                              <div style={{ fontSize: 10, color: "var(--text-dim)" }}>
                                {it.group_path}
                              </div>
                            )}
                          </td>
                          <td><code>{it.host || "-"}</code></td>
                          <td>
                            {it.matched_device_label ? (
                              <span>
                                <strong>{it.matched_device_label}</strong>{" "}
                                <span style={{ fontSize: 10, color: "var(--text-dim)" }}>
                                  ({it.matched_device_vendor})
                                </span>
                              </span>
                            ) : (
                              <span style={{ color: "var(--text-dim)" }}>—</span>
                            )}
                          </td>
                          <td>
                            <span className={`ncm-match-pill status-${it.status}`}>
                              {it.status === "matched"
                                ? "Cocok"
                                : it.status === "unmatched"
                                  ? "Belum di NCM"
                                  : it.status === "ambiguous"
                                    ? `Ambigu (${it.candidate_count})`
                                    : it.protocol}
                            </span>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>

                {ncmMatchItems.some((i) => i.status === "matched") && (
                  <div style={{ display: "flex", justifyContent: "flex-end", marginTop: 8 }}>
                    <button
                      type="button"
                      className="settings-save-btn"
                      style={{ height: 30, padding: "0 14px" }}
                      onClick={handleApplyNcmMatch}
                      disabled={ncmBusy}
                    >
                      {t.ncmApplyMatchBtn} ({ncmMatchItems.filter((i) => i.status === "matched").length} Profil)
                    </button>
                  </div>
                )}
              </div>
            )}
            </div>
          </div>
        </div>

        {/* Footer Modal */}
        <div className="settings-modal-footer">
          <button
            type="button"
            className="settings-cancel-btn"
            onClick={handleCancel}
            title={`${t.cancel} (Esc)`}
          >
            {t.cancel}
          </button>
          <button
            type="submit"
            className="settings-save-btn"
            disabled={!hasChanges}
            title={`${t.save} (Ctrl+S)`}
          >
            {t.save}
          </button>
        </div>
      </form>
    </div>
  );
}
