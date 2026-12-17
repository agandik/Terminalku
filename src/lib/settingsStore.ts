import { appSettingGetAll, appSettingSet, appSettingSetBatch } from "./ipc";

export const SETTING_KEYS = {
  UI_SETTINGS: { sqlite: "ui_settings", local: "remote_app_settings" },
  UI_THEME: { sqlite: "ui_theme", local: "remote_app_theme" },
  UI_LANGUAGE: { sqlite: "ui_language", local: "remote_app_language" },
  WINDOW_GEOMETRY: { sqlite: "window_geometry", local: "remote_app_window_geometry" },
  COMMAND_HISTORY: { sqlite: "command_history", local: "remote_app_command_history" },
} as const;

const MIGRATION_PAIRS = Object.values(SETTING_KEYS);

let cachedSettingsPromise: Promise<Record<string, string>> | null = null;

/**
 * Muat seluruh setting non-rahasia dari SQLite (`app_settings`) sekali per sesi startup,
 * sambil memigrasikan data lama di `localStorage` secara otomatis bila belum ada di SQLite.
 */
export function loadAllSqliteSettings(): Promise<Record<string, string>> {
  if (cachedSettingsPromise) {
    return cachedSettingsPromise;
  }

  cachedSettingsPromise = (async () => {
    try {
      const fromDb = await appSettingGetAll();
      const toMigrate: Record<string, string> = {};

      for (const pair of MIGRATION_PAIRS) {
        const dbVal = fromDb[pair.sqlite];
        if (dbVal === undefined) {
          const localVal = localStorage.getItem(pair.local);
          if (localVal !== null) {
            toMigrate[pair.sqlite] = localVal;
            fromDb[pair.sqlite] = localVal;
          }
        } else {
          // Sinkronkan balik ke localStorage sebagai bootstrap cache first-paint
          try {
            localStorage.setItem(pair.local, dbVal);
          } catch {}
        }
      }

      if (Object.keys(toMigrate).length > 0) {
        await appSettingSetBatch(toMigrate);
      }

      return fromDb;
    } catch (err) {
      console.error("Gagal memuat app_settings dari SQLite, fallback ke localStorage:", err);
      return {};
    }
  })();

  return cachedSettingsPromise;
}

/**
 * Simpan setting ke `localStorage` (cache instan saat startup) sekaligus ke SQLite Rust.
 */
export function persistSetting(sqliteKey: string, localKey: string, value: string): void {
  try {
    localStorage.setItem(localKey, value);
  } catch {}
  void appSettingSet(sqliteKey, value).catch(console.error);
}
