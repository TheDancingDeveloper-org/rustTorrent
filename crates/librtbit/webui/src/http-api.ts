import { throwOnBulkEditFailures } from "./helper/bulkEditFailures";
import {
  AddTorrentResponse,
  AltSpeedConfig,
  AltSpeedSchedule,
  AltSpeedStatus,
  BrowseResponse,
  CategoryInfo,
  CategoryLimitRequest,
  DhtStats,
  ErrorDetails,
  AdvancedConfig,
  ProxyConfig,
  IpFilterConfig,
  FoldersConfig,
  DownloadsConfig,
  NetworkConfig,
  NetworkSettings,
  IndexarrIdentityStatus,
  IndexarrRecentResponse,
  IndexarrSearchResponse,
  IndexarrStatus,
  IndexarrSyncPreferences,
  LimitsConfig,
  ListTorrentsResponse,
  PeerStatsSnapshot,
  RssFeedConfig,
  RssItem,
  RssRule,
  RssRuleEpisode,
  RssSeries,
  RssSeriesCatchUpResult,
  RssSeriesMatch,
  RssNotificationBody,
  RssNotificationTarget,
  RssSettings,
  RtbitAPI,
  SeedLimitsConfig,
  SeedLimits,
  SessionStats,
  TorrentDetails,
  TorrentLimits,
  TorrentStats,
  TorrentLogLine,
  TrackerStatusResponse,
  WebSeedEntry,
} from "./api-types";
import { useAuthStore } from "./stores/authStore";
import { createSession } from "./helper/authSession";
import { buildUploadTorrentUrl } from "./helper/uploadTorrentUrl";

// --- Auth API types ---
export interface AuthStatus {
  auth_enabled: boolean;
  setup_required: boolean;
}

export interface TokenResponse {
  access_token: string;
  refresh_token: string;
  token_type: string;
  expires_in: number;
}

export type ApiKeyRole = "admin" | "read_only";

export interface ApiKeyInfo {
  id: string;
  name: string;
  role: ApiKeyRole;
  created_at: number;
}

export interface CreatedApiKey extends ApiKeyInfo {
  key: string;
}

// Define API URL and base path
const apiUrl = (() => {
  if (window.origin === "null") {
    return "http://localhost:3030";
  }

  const url = new URL(window.location.href);

  // Vite's development server runs on 3031 and forwards API requests to a
  // separately running backend on 3030. The production web UI is served by
  // rtbit itself under /web/ on the API port, so it must use same-origin API
  // requests. The desktop dev shell on 1420 also talks to the backend on 3030.
  if (url.port == "3031" && (url.pathname === "/" || url.pathname === "")) {
    return `${url.protocol}//${url.hostname}:3030`;
  }
  if (url.port == "1420") {
    return `${url.protocol}//${url.hostname}:3030`;
  }

  // Remove "/web" or "/web/" from the end and also ending slash.
  const path = /(.*?)\/?(\/web\/?)?$/.exec(url.pathname)![1] ?? "";
  return path;
})();

const session = createSession({
  store: useAuthStore,
  apiUrl,
  fetchFn: (input, init) => fetch(input, init),
});

/** Resolves the stored session (silent refresh when the access token is expired) before the first data request. */
export const ensureSession = session.ensureFresh;

/** fetch with the bearer token, one refresh and retry on 401. For streaming requests that bypass makeRequest. */
export const authedFetch = session.authedFetch;

const makeBinaryRequest = async (path: string): Promise<ArrayBuffer> => {
  const response = await session.authedFetch(apiUrl + path, {
    method: "GET",
    headers: { Accept: "application/octet-stream" },
  });

  if (response.status === 401) {
    throw new Error("Authentication required");
  }

  if (!response.ok) {
    throw new Error(`HTTP ${response.status}: ${response.statusText}`);
  }

  return response.arrayBuffer();
};

const makeRequest = async (
  method: string,
  path: string,
  data?: any,
  isJson?: boolean,
): Promise<any> => {
  console.log(method, path);
  const url = apiUrl + path;
  const options: RequestInit = {
    method,
    headers: isJson
      ? { Accept: "application/json", "Content-Type": "application/json" }
      : { Accept: "application/json" },
    body: isJson ? JSON.stringify(data) : data,
  };

  const error: ErrorDetails = {
    method: method,
    path: path,
    text: "",
  };

  let response: Response;

  try {
    // Refreshes an expired token first, and on a 401 refreshes and retries once
    response = await session.authedFetch(url, options);
  } catch (e) {
    error.text = "network error";
    return Promise.reject(error);
  }

  if (response.status === 401) {
    // Refresh was refused or the retry was still rejected; the session is
    // expired and the login screen takes over. Never an "unreachable" error.
    error.status = 401;
    error.statusText = "401 Unauthorized";
    error.text = "Session expired. Please log in again.";
    return Promise.reject(error);
  }

  error.status = response.status;
  error.statusText = `${response.status} ${response.statusText}`;

  if (!response.ok) {
    const errorBody = await response.text();
    try {
      const json = JSON.parse(errorBody);
      error.text =
        json.human_readable !== undefined
          ? json.human_readable
          : JSON.stringify(json, null, 2);
    } catch (e) {
      error.text = errorBody;
    }
    return Promise.reject(error);
  }
  const result = await response.json();
  return result;
};

// --- Auth API (no auth headers needed for these) ---
export const AuthAPI = {
  getStatus: async (): Promise<AuthStatus> => {
    const url = apiUrl + "/auth/status";
    const response = await fetch(url);
    if (!response.ok) {
      // If /auth/status returns 404, auth is not available (old server)
      return { auth_enabled: false, setup_required: false };
    }
    return response.json();
  },

  login: async (username: string, password: string): Promise<TokenResponse> => {
    const url = apiUrl + "/auth/login";
    const response = await fetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ username, password }),
    });
    if (!response.ok) {
      const text = await response.text();
      throw new Error(text || "Login failed");
    }
    return response.json();
  },

  setup: async (
    username: string,
    password: string,
    setupToken: string,
  ): Promise<TokenResponse> => {
    const url = apiUrl + "/auth/setup";
    const response = await fetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        username,
        password,
        setup_token: setupToken,
      }),
    });
    if (!response.ok) {
      const text = await response.text();
      throw new Error(text || "Setup failed");
    }
    return response.json();
  },

  // Revokes the refresh token current at send time and clears the local session.
  logout: (): Promise<void> => session.logout(),

  changeCredentials: async (
    currentPassword: string,
    newUsername?: string,
    newPassword?: string,
  ): Promise<void> => {
    const url = apiUrl + "/auth/change_credentials";
    const response = await session.authedFetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        current_password: currentPassword,
        new_username: newUsername || undefined,
        new_password: newPassword || undefined,
      }),
    });
    if (!response.ok) {
      const text = await response.text();
      throw new Error(text || "Failed to change credentials");
    }
  },

  listApiKeys: async (): Promise<ApiKeyInfo[]> => {
    const url = apiUrl + "/auth/api_keys";
    const response = await session.authedFetch(url, { method: "GET" });
    if (!response.ok) {
      const text = await response.text();
      throw new Error(text || "Failed to load API keys");
    }
    return response.json();
  },

  createApiKey: async (
    name: string,
    role: ApiKeyRole,
  ): Promise<CreatedApiKey> => {
    const url = apiUrl + "/auth/api_keys";
    const response = await session.authedFetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name, role }),
    });
    if (!response.ok) {
      const text = await response.text();
      throw new Error(text || "Failed to create API key");
    }
    return response.json();
  },

  deleteApiKey: async (id: string): Promise<void> => {
    const url = apiUrl + `/auth/api_keys/${encodeURIComponent(id)}`;
    const response = await session.authedFetch(url, {
      method: "DELETE",
    });
    if (!response.ok) {
      const text = await response.text();
      throw new Error(text || "Failed to revoke API key");
    }
  },
};

export const API: RtbitAPI & { getVersion: () => Promise<string> } = {
  getStreamLogsUrl: () => apiUrl + "/stream_logs",
  listTorrents: (opts?: {
    withStats?: boolean;
  }): Promise<ListTorrentsResponse> => {
    const url = opts?.withStats ? "/torrents?with_stats=true" : "/torrents";
    return makeRequest("GET", url);
  },
  getTorrentDetails: (index: number): Promise<TorrentDetails> => {
    return makeRequest("GET", `/torrents/${index}`);
  },
  getTorrentStats: (index: number): Promise<TorrentStats> => {
    return makeRequest("GET", `/torrents/${index}/stats/v1`);
  },
  getTrackerStatus: (index: number): Promise<TrackerStatusResponse> => {
    return makeRequest("GET", `/torrents/${index}/trackers`);
  },
  getTorrentLogs: (
    index: number,
    lastKnownId?: number,
  ): Promise<TorrentLogLine[]> => {
    const query =
      lastKnownId === undefined ? "" : `?last_known_id=${lastKnownId}`;
    return makeRequest("GET", `/torrents/${index}/logs${query}`);
  },
  getWebSeeds: (index: number): Promise<WebSeedEntry[]> => {
    return makeRequest("GET", `/torrents/${index}/web_seeds`);
  },
  getPeerStats: (index: number): Promise<PeerStatsSnapshot> => {
    return makeRequest("GET", `/torrents/${index}/peer_stats?state=live`);
  },
  stats: (): Promise<SessionStats> => {
    return makeRequest("GET", "/stats");
  },

  uploadTorrent: (data, opts): Promise<AddTorrentResponse> => {
    const url = buildUploadTorrentUrl(data, opts);
    return makeRequest("POST", url, data);
  },

  updateOnlyFiles: (index: number, files: number[]): Promise<void> => {
    const url = `/torrents/${index}/update_only_files`;
    return makeRequest(
      "POST",
      url,
      {
        only_files: files,
      },
      true,
    );
  },

  pause: (index: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${index}/pause`);
  },

  start: (index: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${index}/start`);
  },

  recheck: (index: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${index}/recheck`);
  },

  setLocation: (index: number, location: string): Promise<void> => {
    return makeRequest(
      "POST",
      `/torrents/${index}/set_location`,
      { location },
      true,
    );
  },

  setSavePath: (index: number, path: string): Promise<void> => {
    return makeRequest(
      "POST",
      `/torrents/${index}/set_save_path`,
      { path },
      true,
    );
  },

  addTrackers: (index: number, trackers: string[]): Promise<void> => {
    return makeRequest(
      "POST",
      `/torrents/${index}/trackers`,
      { trackers },
      true,
    );
  },

  forget: (index: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${index}/forget`);
  },

  delete: (index: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${index}/delete`);
  },
  getVersion: async (): Promise<string> => {
    const r = await makeRequest("GET", "/");
    return r.version;
  },
  getTorrentStreamUrl: (
    index: number,
    file_id: number,
    filename?: string | null,
  ) => {
    let url = apiUrl + `/torrents/${index}/stream/${file_id}`;
    if (filename) {
      url += `/${filename}`;
    }
    return url;
  },
  getPlaylistUrl: (index: number) => {
    return (apiUrl || window.origin) + `/torrents/${index}/playlist`;
  },
  getTorrentHaves: async (index: number): Promise<Uint8Array> => {
    return new Uint8Array(await makeBinaryRequest(`/torrents/${index}/haves`));
  },
  getLimits: (): Promise<LimitsConfig> => {
    return makeRequest("GET", "/torrents/limits");
  },
  getAdvanced: (): Promise<AdvancedConfig> => {
    return makeRequest("GET", "/session/advanced");
  },
  setAdvanced: (config: AdvancedConfig): Promise<void> => {
    return makeRequest("POST", "/session/advanced", config, true);
  },
  getProxy: (): Promise<ProxyConfig> => {
    return makeRequest("GET", "/session/proxy");
  },
  setProxy: (config: ProxyConfig): Promise<void> => {
    return makeRequest("POST", "/session/proxy", config, true);
  },
  getIpFilter: (): Promise<IpFilterConfig> => {
    return makeRequest("GET", "/session/ip-filter");
  },
  setIpFilter: (config: IpFilterConfig): Promise<void> => {
    return makeRequest("POST", "/session/ip-filter", config, true);
  },
  setLimits: (limits: LimitsConfig): Promise<void> => {
    return makeRequest("POST", "/torrents/limits", limits, true);
  },
  getDhtStats: (): Promise<DhtStats> => {
    return makeRequest("GET", "/dht/stats");
  },
  setRustLog: (value: string): Promise<void> => {
    return makeRequest("POST", "/rust_log", value);
  },
  getMetadata: async (index: number): Promise<Uint8Array> => {
    return new Uint8Array(
      await makeBinaryRequest(`/torrents/${index}/metadata`),
    );
  },
  getCategories: (): Promise<Record<string, CategoryInfo>> => {
    return makeRequest("GET", "/torrents/categories");
  },
  createCategory: (
    name: string,
    savePath?: string,
    limits?: CategoryLimitRequest,
  ): Promise<void> => {
    return makeRequest(
      "POST",
      "/torrents/categories",
      { name, save_path: savePath, ...limits },
      true,
    );
  },
  deleteCategory: (name: string): Promise<void> => {
    return makeRequest(
      "DELETE",
      `/torrents/categories/${encodeURIComponent(name)}`,
    );
  },
  setTorrentCategory: (
    torrentId: number,
    category: string | null,
  ): Promise<void> => {
    return makeRequest(
      "POST",
      `/torrents/${torrentId}/set_category`,
      { category },
      true,
    );
  },

  // Tags use the native JSON routes, behind the same bearer auth as the rest
  // of the API (the qbit compat routes refuse the bearer token).
  getTags: (): Promise<string[]> => {
    return makeRequest("GET", "/tags");
  },
  createTags: (tags: string[]): Promise<void> => {
    return makeRequest("POST", "/tags/create", { tags }, true);
  },
  deleteTags: (tags: string[]): Promise<void> => {
    return makeRequest("POST", "/tags/delete", { tags }, true);
  },
  renameTag: (from: string, to: string): Promise<void> => {
    return makeRequest("POST", "/tags/rename", { from, to }, true);
  },
  addTorrentTags: (ids: number[], tags: string[]): Promise<void> => {
    return makeRequest(
      "POST",
      "/torrents/bulk/tags/add",
      { ids, tags },
      true,
    ).then(throwOnBulkEditFailures);
  },
  removeTorrentTags: (ids: number[], tags: string[]): Promise<void> => {
    return makeRequest(
      "POST",
      "/torrents/bulk/tags/remove",
      { ids, tags },
      true,
    ).then(throwOnBulkEditFailures);
  },
  setTorrentTags: (ids: number[], tags: string[]): Promise<void> => {
    return makeRequest(
      "POST",
      "/torrents/bulk/tags/set",
      { ids, tags },
      true,
    ).then(throwOnBulkEditFailures);
  },

  // Alt speed
  getAltSpeed: (): Promise<AltSpeedStatus> => {
    return makeRequest("GET", "/speed/alt");
  },
  toggleAltSpeed: (enabled: boolean): Promise<void> => {
    return makeRequest("POST", "/speed/alt", { enabled }, true);
  },
  setAltSpeedConfig: (config: AltSpeedConfig): Promise<void> => {
    return makeRequest("POST", "/speed/alt/config", config, true);
  },
  getSpeedSchedule: (): Promise<AltSpeedSchedule> => {
    return makeRequest("GET", "/speed/schedule");
  },
  setSpeedSchedule: (schedule: AltSpeedSchedule): Promise<void> => {
    return makeRequest("POST", "/speed/schedule", schedule, true);
  },

  // Seed limits
  getSeedLimits: (): Promise<SeedLimitsConfig> => {
    return makeRequest("GET", "/torrents/seed_limits");
  },
  setSeedLimits: (limits: SeedLimitsConfig): Promise<void> => {
    return makeRequest("POST", "/torrents/seed_limits", limits, true);
  },

  // Per-torrent controls
  setTorrentSeedLimits: (id: number, limits: SeedLimits): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/seed_limits`, limits, true);
  },
  getTorrentLimits: (id: number): Promise<TorrentLimits> => {
    return makeRequest("GET", `/torrents/${id}/limits`);
  },
  setTorrentLimits: (id: number, limits: TorrentLimits): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/limits`, limits, true);
  },
  setSequential: (id: number, enabled: boolean): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/sequential`, { enabled }, true);
  },
  setSuperSeed: (id: number, enabled: boolean): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/super_seeding`, { enabled }, true);
  },
  queueMoveTop: (id: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/queue/top`);
  },
  queueMoveBottom: (id: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/queue/bottom`);
  },
  queueMoveUp: (id: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/queue/up`);
  },
  queueMoveDown: (id: number): Promise<void> => {
    return makeRequest("POST", `/torrents/${id}/queue/down`);
  },

  // Folder management
  getFolders: (): Promise<FoldersConfig> => {
    return makeRequest("GET", "/session/folders");
  },
  setFolders: (config: FoldersConfig): Promise<void> => {
    return makeRequest("POST", "/session/folders", config, true);
  },
  getDownloadsConfig: (): Promise<DownloadsConfig> => {
    return makeRequest("GET", "/session/downloads");
  },
  setDownloadsConfig: (config: DownloadsConfig): Promise<void> => {
    return makeRequest("POST", "/session/downloads", config, true);
  },
  getNetworkConfig: (): Promise<NetworkConfig> => {
    return makeRequest("GET", "/session/network");
  },
  setNetworkConfig: (settings: NetworkSettings): Promise<void> => {
    return makeRequest("POST", "/session/network", settings, true);
  },
  getAcmeIpCert: () => {
    return makeRequest("GET", "/session/acme_ip_cert");
  },
  setAcmeIpCert: (settings) => {
    return makeRequest("POST", "/session/acme_ip_cert", settings, true);
  },
  browseDirectory: (path?: string): Promise<BrowseResponse> => {
    const params = new URLSearchParams();
    if (path) params.set("path", path);
    return makeRequest("GET", `/fs/browse?${params.toString()}`);
  },
};

// --- Indexarr API ---

export const IndexarrAPI = {
  getStatus: (): Promise<IndexarrStatus> => {
    return makeRequest("GET", "/indexarr/status");
  },

  search: (
    query: string,
    filters?: Record<string, string>,
    limit = 50,
    offset = 0,
  ): Promise<IndexarrSearchResponse> => {
    const params = new URLSearchParams();
    params.set("q", query);
    params.set("limit", String(limit));
    params.set("offset", String(offset));
    if (filters) {
      for (const [key, value] of Object.entries(filters)) {
        if (value) params.set(key, value);
      }
    }
    return makeRequest("GET", `/indexarr/search?${params.toString()}`);
  },

  getRecent: (limit = 50): Promise<IndexarrRecentResponse> => {
    return makeRequest("GET", `/indexarr/recent?limit=${limit}`);
  },

  getTrending: (limit = 50): Promise<IndexarrSearchResponse> => {
    return makeRequest("GET", `/indexarr/trending?limit=${limit}`);
  },

  getIdentityStatus: (): Promise<IndexarrIdentityStatus> => {
    return makeRequest("GET", "/indexarr/identity/status");
  },

  acknowledgeIdentity: (): Promise<void> => {
    return makeRequest("POST", "/indexarr/identity/acknowledge");
  },

  getSyncPreferences: (): Promise<IndexarrSyncPreferences> => {
    return makeRequest("GET", "/indexarr/sync/preferences");
  },

  setSyncPreferences: (prefs: {
    import_categories: string[];
    sync_comments: boolean;
  }): Promise<IndexarrSyncPreferences> => {
    return makeRequest("POST", "/indexarr/sync/preferences", prefs, true);
  },
};

// --- RSS API ---

export const RssAPI = {
  // Feed config management
  getFeeds: (): Promise<RssFeedConfig[]> => {
    return makeRequest("GET", "/rss/feeds");
  },

  addFeed: (feed: RssFeedConfig): Promise<void> => {
    return makeRequest("POST", "/rss/feeds", feed, true);
  },

  updateFeed: (name: string, feed: RssFeedConfig): Promise<void> => {
    return makeRequest(
      "PUT",
      `/rss/feeds/${encodeURIComponent(name)}`,
      feed,
      true,
    );
  },

  deleteFeed: (name: string): Promise<void> => {
    return makeRequest("DELETE", `/rss/feeds/${encodeURIComponent(name)}`);
  },

  // Feed items
  getItems: (feed?: string, limit = 500): Promise<RssItem[]> => {
    const params = new URLSearchParams();
    if (feed) params.set("feed", feed);
    params.set("limit", String(limit));
    return makeRequest("GET", `/rss/items?${params.toString()}`);
  },

  downloadItem: (id: string): Promise<void> => {
    return makeRequest("POST", `/rss/items/${encodeURIComponent(id)}/download`);
  },

  // Download rules
  getRules: (): Promise<RssRule[]> => {
    return makeRequest("GET", "/rss/rules");
  },

  addRule: (rule: {
    name: string;
    feed_names: string[];
    category?: string | null;
    priority?: number;
    match_regex: string;
    enabled?: boolean;
    track_episodes?: boolean;
  }): Promise<void> => {
    return makeRequest("POST", "/rss/rules", rule, true);
  },

  updateRule: (
    id: string,
    rule: {
      name: string;
      feed_names: string[];
      category?: string | null;
      priority?: number;
      match_regex: string;
      enabled?: boolean;
      track_episodes?: boolean;
    },
  ): Promise<void> => {
    return makeRequest(
      "PUT",
      `/rss/rules/${encodeURIComponent(id)}`,
      rule,
      true,
    );
  },

  deleteRule: (id: string): Promise<void> => {
    return makeRequest("DELETE", `/rss/rules/${encodeURIComponent(id)}`);
  },

  getRuleEpisodes: (id: string): Promise<RssRuleEpisode[]> => {
    return makeRequest("GET", `/rss/rules/${encodeURIComponent(id)}/episodes`);
  },

  // Tracked series (FlexGet-style)
  getSeries: (): Promise<RssSeries[]> => {
    return makeRequest("GET", "/rss/series");
  },

  addSeries: (series: {
    name: string;
    quality: string | null;
    release_group: string | null;
    feed_names: string[];
    category: string | null;
    destination_path: string | null;
    enabled: boolean;
  }): Promise<void> => {
    return makeRequest("POST", "/rss/series", series, true);
  },

  updateSeries: (
    id: string,
    series: {
      name: string;
      quality: string | null;
      release_group: string | null;
      feed_names: string[];
      category: string | null;
      destination_path: string | null;
      enabled: boolean;
    },
  ): Promise<void> => {
    return makeRequest(
      "PUT",
      `/rss/series/${encodeURIComponent(id)}`,
      series,
      true,
    );
  },

  deleteSeries: (id: string): Promise<void> => {
    return makeRequest("DELETE", `/rss/series/${encodeURIComponent(id)}`);
  },

  getSeriesEpisodes: (id: string): Promise<RssRuleEpisode[]> => {
    return makeRequest("GET", `/rss/series/${encodeURIComponent(id)}/episodes`);
  },

  getSeriesMatches: (id: string): Promise<RssSeriesMatch[]> => {
    return makeRequest("GET", `/rss/series/${encodeURIComponent(id)}/matches`);
  },

  catchUpSeries: (id: string): Promise<RssSeriesCatchUpResult> => {
    return makeRequest(
      "POST",
      `/rss/series/${encodeURIComponent(id)}/catch-up`,
    );
  },

  // Outbound notifications (Webhook, Pushover, Pushbullet)
  getNotifications: (): Promise<RssNotificationTarget[]> => {
    return makeRequest("GET", "/rss/notifications");
  },

  addNotification: (body: RssNotificationBody): Promise<void> => {
    return makeRequest("POST", "/rss/notifications", body, true);
  },

  updateNotification: (
    id: string,
    body: RssNotificationBody,
  ): Promise<void> => {
    return makeRequest(
      "PUT",
      `/rss/notifications/${encodeURIComponent(id)}`,
      body,
      true,
    );
  },

  deleteNotification: (id: string): Promise<void> => {
    return makeRequest("DELETE", `/rss/notifications/${encodeURIComponent(id)}`);
  },

  testNotification: (id: string): Promise<void> => {
    return makeRequest(
      "POST",
      `/rss/notifications/${encodeURIComponent(id)}/test`,
    );
  },

  // Settings
  getSettings: (): Promise<RssSettings> => {
    return makeRequest("GET", "/rss/settings");
  },

  setSettings: (settings: RssSettings): Promise<RssSettings> => {
    return makeRequest("POST", "/rss/settings", settings, true);
  },
};
