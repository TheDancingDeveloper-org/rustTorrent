// Single list of individual settings. The settings search, the restart
// markers and the field labels in each tab are all read from it, so a
// setting's label is written once.

export type SettingsTabId =
  | "general"
  | "folders"
  | "downloads"
  | "speed"
  | "connections"
  | "behaviour"
  | "dht"
  | "security"
  | "http-api"
  | "lets-encrypt"
  | "rss"
  | "advanced"
  | "connection"
  | "backup";

export interface SettingDefinition {
  id: string;
  tab: SettingsTabId;
  label: string;
  // Read-only here: the engine reads it once at startup, so a change needs a restart.
  restartRequired?: boolean;
  // Shown beside the restart marker, saying which CLI flag sets it.
  description?: string;
}

// restartRequired entries were checked against the engine: the listen port and
// listen IP are bound when the session is created, DHT and LSD are created with
// the session (--disable-dht, --disable-lsd), UPnP port forwarding is started
// once (--disable-upnp-port-forward), peer exchange has no switch, the HTTP API listener is bound at startup, and the
// persistence location is read only in main() at startup. There is no runtime
// setter for any of them. The peer port, bind IP, UPnP, DHT and LSD can be
// saved from the UI (POST /session/network) and apply at the next start. The HTTP bind address is display-only: changing it
// here is refused so the web UI cannot be exposed without authentication. The download folder is different: api_set_folders
// applies it live, so it is not marked.
export const SETTINGS: readonly SettingDefinition[] = [
  { id: "download-folder", tab: "folders", label: "Default download folder" },
  {
    id: "completed-folder",
    tab: "folders",
    label: "Completed folder",
    description:
      "Finished downloads move here, keeping their subfolder. Only torrents whose data is in the download folder move; created or shared torrents, and torrents added onto data elsewhere, keep seeding in place.",
  },
  {
    id: "data-directory",
    tab: "folders",
    label: "Data directory",
    restartRequired: true,
    description:
      "Where session state is persisted. Set with --persistence-location.",
  },

  {
    id: "incomplete-file-suffix",
    tab: "downloads",
    label: "Append .part to incomplete files",
  },

  { id: "speed-limit-unit", tab: "speed", label: "Rate limit unit" },
  { id: "download-rate-limit", tab: "speed", label: "Download rate limit" },
  { id: "upload-rate-limit", tab: "speed", label: "Upload rate limit" },
  { id: "peer-limit", tab: "speed", label: "Peer limit" },
  {
    id: "concurrent-init-limit",
    tab: "speed",
    label: "Concurrent init limit",
  },
  {
    id: "alt-speed-enabled",
    tab: "speed",
    label: "Enable alternative speed limits",
  },
  {
    id: "alt-download-limit",
    tab: "speed",
    label: "Alt download limit (KB/s)",
  },
  { id: "alt-upload-limit", tab: "speed", label: "Alt upload limit (KB/s)" },
  { id: "speed-schedule", tab: "speed", label: "Enable schedule" },

  {
    id: "listen-port",
    tab: "connections",
    label: "Listen port",
    restartRequired: true,
    description: "Saved here or set with --listen-port. A saved value wins.",
  },
  {
    id: "listen-ip",
    tab: "connections",
    label: "Bind address (peer listener)",
    restartRequired: true,
    description: "Saved here or set with --listen-ip. A saved value wins.",
  },
  {
    id: "upnp-port-forward",
    tab: "connections",
    label: "UPnP port forward",
    restartRequired: true,
    description: "Saved here, or off with --disable-upnp-port-forward. A saved value wins.",
  },
  {
    id: "pex-enabled",
    tab: "connections",
    label: "Peer exchange (PEX)",
    description: "Always on. There is no flag to turn it off.",
  },
  {
    id: "encryption-mode",
    tab: "connections",
    label: "Encryption mode",
    description:
      "Set here, with --encryption, or [network] encryption in the config file. Applies to new connections only.",
  },
  {
    id: "peer-transport",
    tab: "connections",
    label: "Peer transport",
    description:
      "TCP, uTP or both. Set here, with --peer-transport, or [network] peer_transport in the config file. Applies at the next start.",
  },
  {
    id: "mixed-mode",
    tab: "connections",
    label: "TCP/uTP mixed mode",
    description:
      "Prefer TCP or peer proportional. Set here, with --mixed-mode, or [network] mixed_mode in the config file. Applies at once.",
  },

  { id: "max-active-downloads", tab: "behaviour", label: "Max active downloads" },
  { id: "max-active-uploads", tab: "behaviour", label: "Max active uploads" },
  { id: "max-active-total", tab: "behaviour", label: "Max active total" },

  {
    id: "seed-ratio-enabled",
    tab: "behaviour",
    label: "Limit seed ratio globally",
  },
  { id: "seed-ratio-limit", tab: "behaviour", label: "Ratio limit" },
  {
    id: "seed-time-enabled",
    tab: "behaviour",
    label: "Limit seeding time globally",
  },
  { id: "seed-time-limit", tab: "behaviour", label: "Time limit (hours)" },
  {
    id: "add-start-paused",
    tab: "behaviour",
    label: "Start torrents paused",
  },
  {
    id: "double-click-action",
    tab: "behaviour",
    label: "Double-click action",
  },

  {
    id: "dht-enabled",
    tab: "dht",
    label: "DHT enabled",
    restartRequired: true,
    description: "Saved here, or off with --disable-dht. A saved value wins.",
  },
  {
    id: "lsd-enabled",
    tab: "dht",
    label: "Local service discovery (LSD)",
    restartRequired: true,
    description: "Saved here, or off with --disable-lsd. A saved value wins.",
  },

  { id: "current-password", tab: "security", label: "Current Password" },
  { id: "new-username", tab: "security", label: "New Username" },
  { id: "new-password", tab: "security", label: "New Password" },
  { id: "confirm-password", tab: "security", label: "Confirm New Password" },
  { id: "api-key-name", tab: "security", label: "API Key Name" },
  { id: "api-key-role", tab: "security", label: "API Key Role" },

  {
    id: "http-api-bind-address",
    tab: "http-api",
    label: "HTTP API bind address",
    restartRequired: true,
    description: "Set with --http-api-listen-addr.",
  },

  { id: "feed-history-limit", tab: "rss", label: "Feed History Limit" },
  {
    id: "combine-duplicate-items",
    tab: "rss",
    label: "Combine duplicate items across feeds",
  },

  {
    id: "proxy-url",
    tab: "connection",
    label: "Proxy URL",
    restartRequired: true,
    description:
      "Restart to apply the proxy to trackers, DHT and local discovery. Peer connections use it immediately.",
  },
  { id: "ip-filter", tab: "connection", label: "IP filter" },
  { id: "connect-timeout", tab: "advanced", label: "Connect timeout (seconds)" },
  {
    id: "read-write-timeout",
    tab: "advanced",
    label: "Read/write timeout (seconds)",
  },
  {
    id: "keep-alive-interval",
    tab: "advanced",
    label: "Keep-alive interval (seconds)",
  },
  {
    id: "export-backup",
    tab: "backup",
    label: "Export settings backup (JSON)",
  },
  {
    id: "import-backup",
    tab: "backup",
    label: "Import settings backup (JSON)",
  },
  {
    id: "acme-ip-cert-enabled",
    tab: "lets-encrypt",
    label: "Enable Let's Encrypt IP address certificate (shortlived)",
    description:
      "Uses the ACME shortlived profile (~6-day lifetime) for a raw IPv4 or IPv6 address with http-01 or tls-alpn-01 validation.",
  },
];

/** The registry label for a setting. Throws on an unknown id, so a typo fails loudly. */
export const settingLabel = (id: string): string => {
  const setting = SETTINGS.find((s) => s.id === id);
  if (!setting) throw new Error(`Unknown setting id: ${id}`);
  return setting.label;
};

export const restartRequiredSettings = (
  tab?: SettingsTabId,
): SettingDefinition[] =>
  SETTINGS.filter((s) => s.restartRequired && (!tab || s.tab === tab));
