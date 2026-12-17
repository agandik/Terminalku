import { useEffect } from "react";
import { Keyboard, X } from "lucide-react";
import { useTranslation } from "../lib/i18n";
import { getShortcutGroups } from "../lib/shortcuts";

interface KeyboardShortcutsModalProps {
  onClose: () => void;
}

export function KeyboardShortcutsModal({ onClose }: KeyboardShortcutsModalProps) {
  const { t, language } = useTranslation();
  const groups = getShortcutGroups(language);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (
        e.key === "Escape" ||
        e.key === "F1" ||
        ((e.ctrlKey || e.metaKey) && !e.altKey && (e.key === "/" || e.code === "Slash"))
      ) {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [onClose]);

  return (
    <div className="profile-form-overlay" onClick={onClose}>
      <div
        className="settings-modal-card shortcuts-modal"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="settings-modal-header">
          <div className="settings-modal-title-group">
            <div className="settings-icon-badge">
              <Keyboard size={18} />
            </div>
            <div>
              <h2 className="settings-modal-title">{t.shortcutsTitle}</h2>
              <p className="settings-modal-subtitle">{t.shortcutsSubtitle}</p>
            </div>
          </div>
          <button
            type="button"
            className="settings-close-btn"
            onClick={onClose}
            title={`${t.close} (Esc)`}
          >
            <X size={16} />
          </button>
        </div>

        <div className="settings-modal-body">
          <div className="shortcuts-grid">
            {groups.map((group) => (
              <div key={group.title} className="shortcuts-group">
                <h3 className="shortcuts-group-title">{group.title}</h3>
                <div className="shortcuts-group-list">
                  {group.items.map((item, idx) => (
                    <div key={idx} className="shortcut-row">
                      <span className="shortcut-desc">{item.description}</span>
                      <span className="shortcut-keys">
                        {item.keys.map((k, kIdx) =>
                          k === "/" ? (
                            <span key={kIdx} className="shortcut-sep">/</span>
                          ) : (
                            <kbd key={kIdx} className="shortcut-kbd">{k}</kbd>
                          ),
                        )}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            ))}
          </div>
        </div>

        <div className="settings-modal-footer">
          <button type="button" className="settings-cancel-btn" onClick={onClose}>
            {t.close} (Esc)
          </button>
        </div>
      </div>
    </div>
  );
}
