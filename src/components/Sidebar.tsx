import { useState, useEffect, useRef } from "react";
import { Plus, Search, Pencil, Trash2, Folder, FolderOpen, Download, Upload, CloudUpload } from "lucide-react";
import type { Profile, Protocol } from "../lib/types";
import { listProfiles, deleteProfile, exportProfilesToFile, importProfilesFromFile } from "../lib/ipc";
import { useTranslation } from "../lib/i18n";

const badgeLabel: Record<Protocol, string> = { ssh: "SSH", telnet: "TEL", serial: "SER", ftp: "FTP", local: "LOC" };

function isProfileNcmReady(p: Profile): boolean {
  return Boolean(
    p.ncm_sync_enabled &&
      p.ncm_device_id &&
      (p.protocol === "ssh" || p.protocol === "telnet"),
  );
}

/** Baris sekunder di item profil: user@host, atau port serial untuk protokol serial. */
function hostLabel(p: Profile): string {
  if (p.protocol === "serial") return p.serial_port || "serial";
  return `${p.username ? `${p.username}@` : ""}${p.host}`;
}

interface SidebarProps {
  onConnectProfile: (profile: Profile) => void;
  onAddProfile: () => void;
  onEditProfile: (profile: Profile) => void;
  onSyncProfile?: (profile: Profile) => void;
  onSyncGroup?: (groupName: string, profiles: Profile[]) => void;
  refreshTrigger: number;
  collapsed?: boolean;
  focusSearchTrigger?: number;
  onEscapeToTerminal?: () => void;
}

export function Sidebar({
  onConnectProfile,
  onAddProfile,
  onEditProfile,
  onSyncProfile,
  onSyncGroup,
  refreshTrigger,
  collapsed = false,
  focusSearchTrigger = 0,
  onEscapeToTerminal,
}: SidebarProps) {
  const { t } = useTranslation();
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [search, setSearch] = useState("");
  const [highlightedIdx, setHighlightedIdx] = useState(-1);
  const [expandedGroups, setExpandedGroups] = useState<Record<string, boolean>>({});
  const [contextMenu, setContextMenu] = useState<{ x: number; y: number; profile: Profile } | null>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!focusSearchTrigger) return;
    requestAnimationFrame(() => {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    });
  }, [focusSearchTrigger]);

  useEffect(() => {
    if (!contextMenu) return;
    const close = () => setContextMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setContextMenu(null);
      }
    };
    window.addEventListener("click", close);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [contextMenu]);

  useEffect(() => {
    listProfiles()
      .then((data) => {
        setProfiles(data);
        // Default: buka semua folder yang ada profilnya
        const groups: Record<string, boolean> = {};
        data.forEach((p) => {
          if (p.group_path) {
            groups[p.group_path] = true;
          }
        });
        setExpandedGroups((prev) => ({ ...groups, ...prev }));
      })
      .catch((err) => console.error("Gagal mengambil profil:", err));
  }, [refreshTrigger]);

  const handleDelete = async (e: React.MouseEvent, id: string) => {
    e.stopPropagation();
    if (confirm("Apakah Anda yakin ingin menghapus profil ini?")) {
      try {
        await deleteProfile(id);
        setProfiles((prev) => prev.filter((p) => p.id !== id));
      } catch (err) {
        alert("Gagal menghapus profil: " + err);
      }
    }
  };

  const handleExport = async () => {
    try {
      const saved = await exportProfilesToFile();
      if (saved) alert(`Profil berhasil diekspor ke:\n${saved}`);
    } catch (err) {
      alert("Gagal ekspor profil: " + err);
    }
  };

  const handleImport = async () => {
    try {
      const count = await importProfilesFromFile();
      if (count !== null) {
        alert(`Berhasil mengimpor ${count} profil!`);
        listProfiles().then(setProfiles);
      }
    } catch (err) {
      alert("Gagal impor profil: " + err);
    }
  };

  const toggleGroup = (groupName: string) => {
    setExpandedGroups((prev) => ({
      ...prev,
      [groupName]: !prev[groupName],
    }));
  };

  // Filter profil berdasarkan kata kunci pencarian
  const filteredProfiles = profiles.filter((p) => {
    const matchName = p.name.toLowerCase().includes(search.toLowerCase());
    const matchHost = p.host.toLowerCase().includes(search.toLowerCase());
    const matchGroup = p.group_path.toLowerCase().includes(search.toLowerCase());
    return matchName || matchHost || matchGroup;
  });

  // Pengelompokan profil
  const groups: Record<string, Profile[]> = {};
  const ungrouped: Profile[] = [];

  filteredProfiles.forEach((p) => {
    if (p.group_path) {
      if (!groups[p.group_path]) {
        groups[p.group_path] = [];
      }
      groups[p.group_path].push(p);
    } else {
      ungrouped.push(p);
    }
  });

  // Daftar profil yang terlihat saat ini untuk navigasi keyboard ↑ / ↓ / Enter
  const visibleProfiles: Profile[] = [];
  Object.entries(groups).forEach(([groupName, groupProfiles]) => {
    if (expandedGroups[groupName] !== false) {
      visibleProfiles.push(...groupProfiles);
    }
  });
  visibleProfiles.push(...ungrouped);

  const activeHighlightedProfile =
    highlightedIdx >= 0 && highlightedIdx < visibleProfiles.length
      ? visibleProfiles[highlightedIdx]
      : null;

  const handleSearchKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "ArrowDown") {
      if (visibleProfiles.length === 0) return;
      e.preventDefault();
      setHighlightedIdx((prev) => (prev + 1) % visibleProfiles.length);
    } else if (e.key === "ArrowUp") {
      if (visibleProfiles.length === 0) return;
      e.preventDefault();
      setHighlightedIdx((prev) => (prev <= 0 ? visibleProfiles.length - 1 : prev - 1));
    } else if (e.key === "Enter") {
      if (visibleProfiles.length > 0) {
        e.preventDefault();
        const idx =
          highlightedIdx >= 0 && highlightedIdx < visibleProfiles.length
            ? highlightedIdx
            : 0;
        onConnectProfile(visibleProfiles[idx]);
        setHighlightedIdx(-1);
      }
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      if (search) {
        setSearch("");
        setHighlightedIdx(-1);
      } else {
        setHighlightedIdx(-1);
        searchInputRef.current?.blur();
        onEscapeToTerminal?.();
      }
    }
  };

  return (
    <aside className={`sidebar ${collapsed ? "collapsed" : ""}`}>
      <div className="sidebar-header">
        <h3>{t.savedAccess}</h3>
        <div style={{ display: "flex", gap: "4px" }}>
          <button className="add-profile-btn" onClick={handleExport} title={t.exportProfilesTooltip}>
            <Download size={14} />
          </button>
          <button className="add-profile-btn" onClick={handleImport} title={t.importProfilesTooltip}>
            <Upload size={14} />
          </button>
          <button className="add-profile-btn" onClick={onAddProfile} title={`${t.addProfileTooltip} (Ctrl+Shift+N)`}>
            <Plus size={16} />
          </button>
        </div>
      </div>

      <div className="sidebar-search">
        <Search size={14} />
        <input
          ref={searchInputRef}
          type="text"
          value={search}
          onChange={(e) => {
            setSearch(e.target.value);
            setHighlightedIdx(e.target.value ? 0 : -1);
          }}
          onKeyDown={handleSearchKeyDown}
          placeholder={`${t.searchProfilePlaceholder} (Ctrl+Shift+P)`}
        />
      </div>

      <div className="sidebar-list">
        {/* Render groups */}
        {Object.entries(groups).map(([groupName, groupProfiles]) => {
          const isExpanded = expandedGroups[groupName] !== false;
          const ncmCount = groupProfiles.filter(isProfileNcmReady).length;
          return (
            <div key={groupName} className="profile-group">
              <div className="group-title" onClick={() => toggleGroup(groupName)}>
                <span className="folder-icon">
                  {isExpanded ? <FolderOpen size={14} /> : <Folder size={14} />}
                </span>
                <span className="group-name">{groupName}</span>
                <span className="group-count">({groupProfiles.length})</span>
                {ncmCount > 0 && onSyncGroup && (
                  <button
                    type="button"
                    className="group-sync-btn"
                    title={`${t.ncmSyncGroupBtn} "${groupName}" (${ncmCount} perangkat)`}
                    onClick={(e) => {
                      e.stopPropagation();
                      onSyncGroup(groupName, groupProfiles);
                    }}
                  >
                    <CloudUpload size={12} />
                    <span>{ncmCount}</span>
                  </button>
                )}
              </div>

              {isExpanded && (
                <div className="group-items">
                  {groupProfiles.map((p) => (
                    <ProfileItem
                      key={p.id}
                      profile={p}
                      isHighlighted={activeHighlightedProfile?.id === p.id}
                      onConnect={onConnectProfile}
                      onEdit={onEditProfile}
                      onSync={onSyncProfile}
                      onDelete={(e) => handleDelete(e, p.id)}
                      onContextMenu={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        setContextMenu({ x: e.clientX, y: e.clientY, profile: p });
                      }}
                    />
                  ))}
                </div>
              )}
            </div>
          );
        })}

        {/* Render ungrouped */}
        {ungrouped.length > 0 && (
          <div className="profile-group">
            {Object.keys(groups).length > 0 && (
              <div className="group-title-divider">Lainnya</div>
            )}
            <div className="group-items no-padding">
              {ungrouped.map((p) => (
                <ProfileItem
                  key={p.id}
                  profile={p}
                  isHighlighted={activeHighlightedProfile?.id === p.id}
                  onConnect={onConnectProfile}
                  onEdit={onEditProfile}
                  onSync={onSyncProfile}
                  onDelete={(e) => handleDelete(e, p.id)}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    setContextMenu({ x: e.clientX, y: e.clientY, profile: p });
                  }}
                />
              ))}
            </div>
          </div>
        )}

        {profiles.length === 0 && (
          <div className="sidebar-empty">Belum ada profil tersimpan. Klik + untuk membuat.</div>
        )}
      </div>

      {contextMenu && (
        <div
          className="ncm-context-menu"
          style={{ top: contextMenu.y, left: contextMenu.x }}
          onClick={(e) => e.stopPropagation()}
        >
          {onSyncProfile && (
            <button
              type="button"
              className="ncm-context-item"
              disabled={!isProfileNcmReady(contextMenu.profile)}
              onClick={() => {
                const target = contextMenu.profile;
                setContextMenu(null);
                onSyncProfile(target);
              }}
            >
              <CloudUpload size={13} />
              <span>
                {isProfileNcmReady(contextMenu.profile)
                  ? t.ncmSyncBtn
                  : "Sync ke NCM (Belum ditautkan)"}
              </span>
            </button>
          )}
          <button
            type="button"
            className="ncm-context-item"
            onClick={() => {
              const target = contextMenu.profile;
              setContextMenu(null);
              onEditProfile(target);
            }}
          >
            <Pencil size={13} />
            <span>{t.edit} Profil</span>
          </button>
        </div>
      )}
    </aside>
  );
}

function ProfileItem({
  profile,
  isHighlighted = false,
  onConnect,
  onEdit,
  onSync,
  onDelete,
  onContextMenu,
}: {
  profile: Profile;
  isHighlighted?: boolean;
  onConnect: (p: Profile) => void;
  onEdit: (p: Profile) => void;
  onSync?: (p: Profile) => void;
  onDelete: (e: React.MouseEvent) => void;
  onContextMenu: (e: React.MouseEvent) => void;
}) {
  const itemRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (isHighlighted) {
      itemRef.current?.scrollIntoView({ block: "nearest" });
    }
  }, [isHighlighted]);

  const ncmReady = isProfileNcmReady(profile);
  const ncmStatusClass =
    profile.ncm_last_status === "ok"
      ? "ok"
      : profile.ncm_last_status?.startsWith("error")
        ? "err"
        : "ready";
  const ncmTooltip = ncmReady
    ? `NCM Sync aktif (${profile.ncm_device_id})${
        profile.ncm_last_sync_at
          ? ` · Terakhir: ${new Date(profile.ncm_last_sync_at).toLocaleString()} (${profile.ncm_last_status || "ok"})`
          : ""
      }`
    : undefined;

  return (
    <div
      ref={itemRef}
      tabIndex={0}
      className={`profile-item${isHighlighted ? " kb-selected" : ""}`}
      onClick={() => onConnect(profile)}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onConnect(profile);
        }
      }}
      onContextMenu={onContextMenu}
    >
      <span className={`tab-badge badge-${profile.protocol}`}>
        {badgeLabel[profile.protocol]}
      </span>
      <div className="profile-info">
        <span className="profile-name" title={profile.name}>
          {profile.name}
        </span>
        <span className="profile-host" title={hostLabel(profile)}>
          {hostLabel(profile)}
        </span>
      </div>
      {ncmReady && (
        <span
          className={`ncm-indicator ncm-indicator-${ncmStatusClass}`}
          title={ncmTooltip}
        />
      )}
      <div className="profile-actions">
        {ncmReady && onSync && (
          <button
            className="action-btn ncm-sync"
            title="Sync ke NCM"
            onClick={(e) => {
              e.stopPropagation();
              onSync(profile);
            }}
          >
            <CloudUpload size={13} />
          </button>
        )}
        <button
          className="action-btn edit"
          title="Edit"
          onClick={(e) => {
            e.stopPropagation();
            onEdit(profile);
          }}
        >
          <Pencil size={13} />
        </button>
        <button className="action-btn delete" title="Hapus" onClick={onDelete}>
          <Trash2 size={13} />
        </button>
      </div>
    </div>
  );
}
