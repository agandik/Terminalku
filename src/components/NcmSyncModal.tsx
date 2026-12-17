import { useEffect, useRef, useState } from "react";
import {
  CloudUpload,
  X,
  CheckCircle2,
  AlertTriangle,
  XCircle,
  Loader2,
  ShieldAlert,
  Ban,
  RotateCcw,
} from "lucide-react";
import { ncmGetConfig, ncmSyncProfile, ncmSyncGroup, ncmSyncCancel } from "../lib/ipc";
import type {
  Profile,
  NcmPayloadKind,
  NcmSyncResult,
  SyncProgressEvent,
} from "../lib/types";

export type NcmSyncTarget =
  | { kind: "profile"; profile: Profile }
  | { kind: "group"; groupName: string; profiles: Profile[] };

interface NcmSyncModalProps {
  target: NcmSyncTarget;
  onClose: () => void;
  onSyncCompleted: () => void;
}

interface StepLog {
  key: string;
  label: string;
  status: "running" | "ok" | "warning" | "error";
  detail?: string;
  snippet?: string;
}

interface DeviceRunState {
  profileId: string;
  profileName: string;
  host: string;
  phaseLabel: string;
  steps: StepLog[];
  result?: NcmSyncResult;
}

const ALL_KINDS: { id: NcmPayloadKind; label: string }[] = [
  { id: "config", label: "Running Config" },
  { id: "status", label: "Interface Status" },
  { id: "neighbors", label: "Neighbors (CDP/LLDP)" },
  { id: "mac", label: "MAC Table" },
  { id: "arp", label: "ARP Table" },
];

export function NcmSyncModal({ target, onClose, onSyncCompleted }: NcmSyncModalProps) {
  const [selectedKinds, setSelectedKinds] = useState<NcmPayloadKind[]>([
    "config",
    "status",
    "neighbors",
    "mac",
    "arp",
  ]);
  const [strictMode, setStrictMode] = useState(true);
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [topError, setTopError] = useState<string | null>(null);
  const [runs, setRuns] = useState<Record<string, DeviceRunState>>({});

  const targetProfiles: Profile[] =
    target.kind === "profile"
      ? [target.profile]
      : target.profiles.filter(
          (p) =>
            p.ncm_sync_enabled &&
            Boolean(p.ncm_device_id) &&
            (p.protocol === "ssh" || p.protocol === "telnet"),
        );

  useEffect(() => {
    ncmGetConfig()
      .then((cfg) => setStrictMode(cfg.strict_mode))
      .catch(console.error);
  }, []);

  const toggleKind = (kind: NcmPayloadKind) => {
    if (running) return;
    setSelectedKinds((prev) =>
      prev.includes(kind) ? prev.filter((k) => k !== kind) : [...prev, kind],
    );
  };

  const handleProgressEvent = (ev: SyncProgressEvent) => {
    setRuns((prev) => {
      const pid = ev.profile_id;
      const fallbackProfile = targetProfiles.find((p) => p.id === pid);
      const cur: DeviceRunState = prev[pid] ?? {
        profileId: pid,
        profileName: fallbackProfile?.name || pid,
        host: fallbackProfile?.host || "",
        phaseLabel: "Menunggu...",
        steps: [],
      };

      const next: DeviceRunState = {
        ...cur,
        steps: [...cur.steps],
      };

      switch (ev.stage) {
        case "connecting":
          next.profileName = ev.profile_name;
          next.phaseLabel = `Menghubungkan headless ke ${ev.profile_name}...`;
          break;
        case "enabling":
          next.phaseLabel = "Menjalankan Cisco Auto-Enable...";
          next.steps.push({
            key: "enable",
            label: "Auto-Enable (`enable`)",
            status: "running",
          });
          break;
        case "running_command": {
          // Tandai step enable selesai bila sebelumnya masih running
          next.steps = next.steps.map((s) =>
            s.key === "enable" && s.status === "running"
              ? { ...s, status: "ok", detail: "Privileged (#)" }
              : s,
          );
          next.phaseLabel = `Command ${ev.index}/${ev.total}: ${ev.command}`;
          next.steps.push({
            key: `${ev.kind}-${ev.index}`,
            label: `[${ev.kind}] ${ev.command}`,
            status: "running",
          });
          break;
        }
        case "command_ok": {
          const idx = next.steps.findIndex((s) => s.status === "running");
          const item: StepLog = {
            key: `${ev.kind}-ok-${next.steps.length}`,
            label: `[${ev.kind}] ${ev.command}`,
            status: "ok",
            detail: `${ev.bytes.toLocaleString()} B · ${ev.duration_ms} ms`,
          };
          if (idx >= 0) next.steps[idx] = item;
          else next.steps.push(item);
          break;
        }
        case "command_warning": {
          const idx = next.steps.findIndex((s) => s.status === "running");
          const item: StepLog = {
            key: `${ev.kind}-warn-${next.steps.length}`,
            label: `[${ev.kind}] ${ev.command}`,
            status: "warning",
            detail: ev.message,
            snippet: ev.snippet || undefined,
          };
          if (idx >= 0) next.steps[idx] = item;
          else next.steps.push(item);
          break;
        }
        case "command_error": {
          const idx = next.steps.findIndex((s) => s.status === "running");
          const item: StepLog = {
            key: `${ev.kind}-err-${next.steps.length}`,
            label: `[${ev.kind}] ${ev.command}`,
            status: "error",
            detail: ev.message,
            snippet: ev.snippet || undefined,
          };
          if (idx >= 0) next.steps[idx] = item;
          else next.steps.push(item);
          next.phaseLabel = "Dihentikan (Fail-Fast)";
          break;
        }
        case "uploading":
          next.phaseLabel = "Mengunggah payload ke server NCM...";
          break;
        case "aborted":
          next.phaseLabel = `Dihentikan: ${ev.reason}`;
          break;
        case "done":
          next.result = ev.result;
          next.phaseLabel = ev.result.ok
            ? "Selesai & tersimpan di NCM"
            : ev.result.aborted
              ? "Dibatalkan"
              : "Gagal";
          break;
      }

      return { ...prev, [pid]: next };
    });
  };

  const handleStart = async () => {
    if (selectedKinds.length === 0) {
      setTopError("Pilih minimal 1 jenis data yang ingin ditarik.");
      return;
    }
    setTopError(null);
    setCancelling(false);
    setRunning(true);

    const initialRuns: Record<string, DeviceRunState> = {};
    for (const p of targetProfiles) {
      initialRuns[p.id] = {
        profileId: p.id,
        profileName: p.name,
        host: p.host,
        phaseLabel: "Antrean...",
        steps: [],
      };
    }
    setRuns(initialRuns);

    try {
      if (target.kind === "profile") {
        await ncmSyncProfile(
          target.profile.id,
          selectedKinds,
          strictMode,
          handleProgressEvent,
        );
      } else {
        await ncmSyncGroup(
          target.groupName,
          selectedKinds,
          strictMode,
          handleProgressEvent,
        );
      }
      onSyncCompleted();
    } catch (err) {
      setTopError(typeof err === "string" ? err : String(err));
    } finally {
      setRunning(false);
      setCancelling(false);
    }
  };

  const handleCancelSync = async () => {
    setCancelling(true);
    try {
      await ncmSyncCancel();
    } catch (err) {
      console.error("Cancel NCM sync error:", err);
    }
  };

  const runningRef = useRef(running);
  runningRef.current = running;
  const canStart = selectedKinds.length > 0 && targetProfiles.length > 0;
  const canStartRef = useRef(canStart);
  canStartRef.current = canStart;
  const startRef = useRef(handleStart);
  startRef.current = handleStart;
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (!runningRef.current) {
          e.preventDefault();
          e.stopPropagation();
          onCloseRef.current();
        }
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key === "Enter") {
        if (!runningRef.current && canStartRef.current) {
          e.preventDefault();
          e.stopPropagation();
          void startRef.current();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const runList = Object.values(runs);
  const hasStarted = runList.length > 0;
  const doneCount = runList.filter((r) => r.result !== undefined).length;
  const okCount = runList.filter((r) => r.result?.ok).length;

  return (
    <div
      className="profile-form-overlay"
      onClick={() => {
        if (!running) onClose();
      }}
    >
      <div
        className="settings-modal-card ncm-sync-modal"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="settings-modal-header">
          <div className="settings-modal-title-group">
            <div className="settings-icon-badge">
              <CloudUpload size={18} />
            </div>
            <div>
              <h2 className="settings-modal-title">
                {target.kind === "profile"
                  ? `Sync ke NCM — ${target.profile.name}`
                  : `Sync Grup "${target.groupName}" (${targetProfiles.length} Perangkat)`}
              </h2>
              <p className="settings-modal-subtitle">
                {target.kind === "profile"
                  ? `${target.profile.protocol.toUpperCase()} · ${target.profile.host} · Read-Only Collector`
                  : `Eksekusi berurutan 1 per 1 dengan keamanan Fail-Fast Read-Only`}
              </p>
            </div>
          </div>
          <button
            type="button"
            className="settings-close-btn"
            onClick={onClose}
            disabled={running}
            title="Tutup"
          >
            <X size={16} />
          </button>
        </div>

        <div className="settings-modal-body">
          {/* Pilihan jenis payload & Strict Mode */}
          <div className="settings-section">
            <div className="ncm-kinds-grid">
              {ALL_KINDS.map((k) => {
                const checked = selectedKinds.includes(k.id);
                return (
                  <label key={k.id} className={`ncm-kind-chip ${checked ? "active" : ""}`}>
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={running}
                      onChange={() => toggleKind(k.id)}
                    />
                    <span>{k.label}</span>
                  </label>
                );
              })}
            </div>

            <div className="settings-toggle-row" style={{ marginTop: 12 }}>
              <div className="settings-toggle-info">
                <div className="settings-toggle-title">
                  <ShieldAlert size={14} />
                  <span>Strict Mode (Fail-Fast)</span>
                </div>
                <div className="settings-toggle-desc">
                  Hentikan eksekusi seketika bila ada command error atau <code>--More--</code>, dan batalkan pengiriman ke NCM.
                </div>
              </div>
              <label className="toggle-switch">
                <input
                  type="checkbox"
                  checked={strictMode}
                  disabled={running}
                  onChange={(e) => setStrictMode(e.target.checked)}
                />
                <span className="toggle-slider" />
              </label>
            </div>
          </div>

          {topError && (
            <div className="ncm-banner-err">
              <XCircle size={15} />
              <span>{topError}</span>
            </div>
          )}

          {/* Ringkasan grup jika sudah mulai */}
          {hasStarted && target.kind === "group" && (
            <div className="ncm-group-summary-bar">
              <span>
                Progres Grup: <strong>{doneCount}/{targetProfiles.length}</strong> selesai
              </span>
              <span>
                Berhasil: <strong style={{ color: "var(--ok)" }}>{okCount}</strong> · Gagal:{" "}
                <strong style={{ color: doneCount - okCount > 0 ? "var(--err)" : "inherit" }}>
                  {doneCount - okCount}
                </strong>
              </span>
            </div>
          )}

          {/* Timeline Perangkat */}
          {hasStarted && (
            <div className="ncm-runs-list">
              {runList.map((run) => (
                <div key={run.profileId} className="ncm-run-card">
                  <div className="ncm-run-card-head">
                    <div>
                      <strong>{run.profileName}</strong>
                      <span className="ncm-run-host">{run.host}</span>
                    </div>
                    <span
                      className={`ncm-run-status ${
                        run.result
                          ? run.result.ok
                            ? "ok"
                            : "err"
                          : "running"
                      }`}
                    >
                      {run.result ? (
                        run.result.ok ? (
                          <CheckCircle2 size={13} />
                        ) : (
                          <XCircle size={13} />
                        )
                      ) : (
                        <Loader2 size={13} className="spin-icon" />
                      )}
                      {run.phaseLabel}
                    </span>
                  </div>

                  {run.steps.length > 0 && (
                    <div className="ncm-step-list">
                      {run.steps.map((s) => (
                        <div key={s.key} className={`ncm-step-row status-${s.status}`}>
                          <div className="ncm-step-main">
                            <span className="ncm-step-icon">
                              {s.status === "running" && <Loader2 size={13} className="spin-icon" />}
                              {s.status === "ok" && <CheckCircle2 size={13} />}
                              {s.status === "warning" && <AlertTriangle size={13} />}
                              {s.status === "error" && <XCircle size={13} />}
                            </span>
                            <code className="ncm-step-cmd">{s.label}</code>
                            {s.detail && <span className="ncm-step-detail">{s.detail}</span>}
                          </div>
                          {s.snippet && <pre className="ncm-snippet-box">{s.snippet}</pre>}
                        </div>
                      ))}
                    </div>
                  )}

                  {run.result?.error && (
                    <div className="ncm-banner-err" style={{ marginTop: 8 }}>
                      <XCircle size={14} />
                      <div style={{ flex: 1 }}>
                        <div>{run.result.error}</div>
                        {run.result.error_snippet && (
                          <pre className="ncm-snippet-box" style={{ marginTop: 6 }}>
                            {run.result.error_snippet}
                          </pre>
                        )}
                      </div>
                    </div>
                  )}

                  {run.result?.ok && run.result.response && (
                    <div className="ncm-summary-grid">
                      <div className="ncm-summary-item">
                        <span>Config</span>
                        <strong>
                          {run.result.response.configChanged
                            ? "Berubah (revisi baru)"
                            : "Identik (tidak duplikat)"}
                        </strong>
                      </div>
                      <div className="ncm-summary-item">
                        <span>Versi / Redaksi</span>
                        <strong>
                          v{run.result.response.deviceVersion} ·{" "}
                          {run.result.response.redactedSecrets.reduce(
                            (acc, r) => acc + r.count,
                            0,
                          )}{" "}
                          secret
                        </strong>
                      </div>
                      {Object.entries(run.result.response.applied || {}).map(([field, info]) => (
                        <div key={field} className="ncm-summary-item">
                          <span>{field}</span>
                          <strong>
                            {typeof info === "object" && info !== null
                              ? Object.entries(info)
                                  .map(([k, v]) => `${k}: ${String(v)}`)
                                  .join(", ")
                              : String(info)}
                          </strong>
                        </div>
                      ))}
                    </div>
                  )}

                  {run.result && run.result.warnings.length > 0 && (
                    <div className="ncm-warn-box">
                      {run.result.warnings.map((w, i) => (
                        <div key={i}>⚠️ {w}</div>
                      ))}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="settings-modal-footer">
          {running ? (
            <button
              type="button"
              className="settings-cancel-btn"
              style={{ color: "var(--err)", borderColor: "var(--err-ring)", display: "inline-flex", alignItems: "center", gap: 6 }}
              onClick={handleCancelSync}
              disabled={cancelling}
            >
              <Ban size={14} />
              {cancelling ? "Membatalkan..." : "Batalkan Sync"}
            </button>
          ) : (
            <>
              <button type="button" className="settings-cancel-btn" onClick={onClose}>
                Tutup
              </button>
              <button
                type="button"
                className="settings-save-btn"
                style={{ display: "inline-flex", alignItems: "center", gap: 6 }}
                onClick={handleStart}
                disabled={selectedKinds.length === 0 || targetProfiles.length === 0}
              >
                {hasStarted ? <RotateCcw size={14} /> : <CloudUpload size={14} />}
                {hasStarted ? "Sync Ulang" : "Mulai Sync"}
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
