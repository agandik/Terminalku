//! Wrapper untuk keyring OS agar menyimpan kredensial (password/passphrase) secara aman.

use keyring::Entry;
use zeroize::Zeroizing;

const SERVICE_NAME: &str = "remote-app";
const APP_MASTER_KEY: &str = "app-master-password";
const NCM_API_TOKEN_KEY: &str = "ncm-api-token";

fn make_username(profile_id: &str) -> String {
    format!("profile-{}", profile_id)
}

fn make_enable_username(profile_id: &str) -> String {
    format!("enable-{}", profile_id)
}

/// Simpan password ke OS credential store.
pub fn set_password(profile_id: &str, password: &str) -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, &make_username(profile_id))
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .set_password(password)
        .map_err(|e| format!("Gagal menyimpan password ke keyring: {e}"))
}

/// Ambil password dari OS credential store.
/// Dibungkus `Zeroizing` (D-29) agar isi memori dihapus otomatis saat di-drop,
/// sehingga kredensial tidak tertinggal di heap lebih lama dari perlu.
pub fn get_password(profile_id: &str) -> Result<Zeroizing<String>, String> {
    let entry = Entry::new(SERVICE_NAME, &make_username(profile_id))
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .get_password()
        .map(Zeroizing::new)
        .map_err(|e| format!("Gagal mengambil password dari keyring: {e}"))
}

/// Hapus password dari OS credential store.
pub fn delete_password(profile_id: &str) -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, &make_username(profile_id))
        .map_err(|e| format!("Keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(_) => Ok(()),
        // Jika entry tidak ditemukan, anggap sukses (sudah terhapus)
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Gagal menghapus password dari keyring: {e}")),
    }
}

/// Simpan Cisco Enable Password ke OS credential store (D-36).
pub fn set_enable_password(profile_id: &str, password: &str) -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, &make_enable_username(profile_id))
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .set_password(password)
        .map_err(|e| format!("Gagal menyimpan enable password ke keyring: {e}"))
}

/// Ambil Cisco Enable Password dari OS credential store (D-36, D-29 Zeroizing).
pub fn get_enable_password(profile_id: &str) -> Result<Zeroizing<String>, String> {
    let entry = Entry::new(SERVICE_NAME, &make_enable_username(profile_id))
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .get_password()
        .map(Zeroizing::new)
        .map_err(|e| format!("Gagal mengambil enable password dari keyring: {e}"))
}

/// Hapus Cisco Enable Password dari OS credential store (D-36).
pub fn delete_enable_password(profile_id: &str) -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, &make_enable_username(profile_id))
        .map_err(|e| format!("Keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(_) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Gagal menghapus enable password dari keyring: {e}")),
    }
}

/// Simpan Master Password aplikasi ke OS credential store (D-35).
pub fn set_app_password(password: &str) -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, APP_MASTER_KEY)
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .set_password(password)
        .map_err(|e| format!("Gagal menyimpan password aplikasi ke keyring: {e}"))
}

/// Verifikasi apakah password aplikasi cocok dengan yang tersimpan di OS credential store (D-35).
pub fn verify_app_password(candidate: &str) -> Result<bool, String> {
    let entry = Entry::new(SERVICE_NAME, APP_MASTER_KEY)
        .map_err(|e| format!("Keyring init error: {e}"))?;
    let stored = entry
        .get_password()
        .map(Zeroizing::new)
        .map_err(|e| format!("Gagal membaca password aplikasi dari keyring: {e}"))?;
    Ok(stored.as_str() == candidate)
}

/// Hapus Master Password aplikasi dari OS credential store (D-35).
pub fn delete_app_password() -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, APP_MASTER_KEY)
        .map_err(|e| format!("Keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(_) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Gagal menghapus password aplikasi dari keyring: {e}")),
    }
}

/// Cek apakah Master Password aplikasi tersedia di keyring (D-35).
pub fn has_app_password() -> bool {
    if let Ok(entry) = Entry::new(SERVICE_NAME, APP_MASTER_KEY) {
        entry.get_password().map(Zeroizing::new).is_ok()
    } else {
        false
    }
}

/// Simpan API Token NCM (`nad_...`) ke OS credential store (D-38).
pub fn set_ncm_token(token: &str) -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, NCM_API_TOKEN_KEY)
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .set_password(token)
        .map_err(|e| format!("Gagal menyimpan API Token NCM ke keyring: {e}"))
}

/// Ambil API Token NCM dari OS credential store (D-38, D-29 Zeroizing).
pub fn get_ncm_token() -> Result<Zeroizing<String>, String> {
    let entry = Entry::new(SERVICE_NAME, NCM_API_TOKEN_KEY)
        .map_err(|e| format!("Keyring init error: {e}"))?;
    entry
        .get_password()
        .map(Zeroizing::new)
        .map_err(|e| format!("API Token NCM belum tersimpan di keyring: {e}"))
}

/// Hapus API Token NCM dari OS credential store (D-38).
pub fn delete_ncm_token() -> Result<(), String> {
    let entry = Entry::new(SERVICE_NAME, NCM_API_TOKEN_KEY)
        .map_err(|e| format!("Keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(_) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Gagal menghapus API Token NCM dari keyring: {e}")),
    }
}

/// Cek apakah API Token NCM tersedia di OS credential store (D-38).
pub fn has_ncm_token() -> bool {
    if let Ok(entry) = Entry::new(SERVICE_NAME, NCM_API_TOKEN_KEY) {
        entry.get_password().map(Zeroizing::new).is_ok()
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keyring() {
        let id = "test-profile-123";
        let pwd = "mypassword";
        if set_password(id, pwd).is_ok() {
            let res = get_password(id).unwrap();
            assert_eq!(res.as_str(), pwd);
            delete_password(id).unwrap();
        }
    }
}
