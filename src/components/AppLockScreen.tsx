import { useState, useRef } from "react";
import {
  Lock,
  KeyRound,
  Eye,
  EyeOff,
  AlertCircle,
  AlertTriangle,
  Loader2,
  ArrowRight,
  ShieldCheck,
} from "lucide-react";
import { verifyAppLockPassword } from "../lib/ipc";
import { useTranslation } from "../lib/i18n";
import { TerminalkuLogo } from "./TerminalkuLogo";

interface AppLockScreenProps {
  onUnlock: () => void;
}

export function AppLockScreen({ onUnlock }: AppLockScreenProps) {
  const { t } = useTranslation();
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [capsLockOn, setCapsLockOn] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [verifying, setVerifying] = useState(false);
  const [shaking, setShaking] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);

  const triggerWrongFeedback = (message: string) => {
    setError(message);
    setShaking(false);
    requestAnimationFrame(() => {
      setShaking(true);
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!password || verifying) return;

    setVerifying(true);
    setError(null);
    try {
      const ok = await verifyAppLockPassword(password);
      if (ok) {
        setPassword("");
        onUnlock();
      } else {
        triggerWrongFeedback(t.appLockWrongPwd);
      }
    } catch (err) {
      triggerWrongFeedback(typeof err === "string" ? err : String(err));
    } finally {
      setVerifying(false);
    }
  };

  const handleKeyState = (e: React.KeyboardEvent<HTMLInputElement>) => {
    setCapsLockOn(e.getModifierState("CapsLock"));
    if (e.key === "Escape") {
      e.preventDefault();
      setPassword("");
      setError(null);
    }
  };

  return (
    <div className="app-lock-container">
      <form className="app-lock-card" onSubmit={handleSubmit} noValidate>
        <div className="app-lock-header">
          <div className="app-lock-logo-frame">
            <TerminalkuLogo size={40} showTile={true} />
          </div>
          <div className="app-lock-eyebrow">
            <Lock size={11} aria-hidden="true" />
            <span>TERMINALKU</span>
          </div>
          <h1 className="app-lock-title">{t.appLockScreenTitle}</h1>
          <p className="app-lock-subtitle">{t.appLockScreenSubtitle}</p>
        </div>

        <div className="app-lock-field">
          <div
            className={`app-lock-input-wrap${error ? " has-error" : ""}${shaking ? " is-shaking" : ""}`}
            onAnimationEnd={() => setShaking(false)}
          >
            <KeyRound size={15} className="app-lock-lead-icon" aria-hidden="true" />
            <input
              ref={inputRef}
              type={showPassword ? "text" : "password"}
              className="app-lock-input"
              value={password}
              onChange={(e) => {
                setPassword(e.target.value);
                if (error) setError(null);
              }}
              onKeyDown={handleKeyState}
              onKeyUp={(e) => setCapsLockOn(e.getModifierState("CapsLock"))}
              onBlur={() => setCapsLockOn(false)}
              placeholder={t.appLockPlaceholder}
              autoComplete="current-password"
              spellCheck={false}
              aria-label={t.appLockPlaceholder}
              aria-invalid={Boolean(error)}
              autoFocus
              required
            />
            <button
              type="button"
              className="app-lock-eye-btn"
              onClick={() => {
                setShowPassword((s) => !s);
                inputRef.current?.focus();
              }}
              aria-label={showPassword ? t.appLockHidePwd : t.appLockShowPwd}
              aria-pressed={showPassword}
              title={showPassword ? t.appLockHidePwd : t.appLockShowPwd}
            >
              {showPassword ? <EyeOff size={15} /> : <Eye size={15} />}
            </button>
          </div>

          <div className="app-lock-feedback" aria-live="polite">
            {error ? (
              <div className="app-lock-error">
                <AlertCircle size={13} aria-hidden="true" />
                <span>{error}</span>
              </div>
            ) : capsLockOn ? (
              <div className="app-lock-caps-warn">
                <AlertTriangle size={13} aria-hidden="true" />
                <span>{t.appLockCapsLock}</span>
              </div>
            ) : null}
          </div>
        </div>

        <button
          type="submit"
          className="app-lock-submit-btn"
          disabled={verifying || !password}
        >
          {verifying ? (
            <>
              <Loader2 size={15} className="spin-icon" aria-hidden="true" />
              <span>{t.appLockVerifying}</span>
            </>
          ) : (
            <>
              <span>{t.appLockUnlockBtn}</span>
              <ArrowRight size={15} aria-hidden="true" />
            </>
          )}
        </button>

        <div className="app-lock-footer">
          <ShieldCheck size={12} aria-hidden="true" />
          <span>{t.appLockFooterHint}</span>
        </div>
      </form>
    </div>
  );
}
