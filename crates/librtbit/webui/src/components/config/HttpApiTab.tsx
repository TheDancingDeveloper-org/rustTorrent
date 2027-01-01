import React, { useContext, useEffect, useState } from "react";
import { APIContext } from "../../context";
import { AcmeIpCertSettings, NetworkConfig } from "../../api-types";
import { RestartNotes } from "./SettingNotes";
import { InfoRow } from "../forms/SettingRow";
import {
  saveButtonClass,
  settingInputClass,
  settingSelectClass,
} from "../forms/settingRowStyles";
import { settingLabel } from "./settingsRegistry";

export const HttpApiTab: React.FC = () => {
  const API = useContext(APIContext);
  const [network, setNetwork] = useState<NetworkConfig | null>(null);
  const [acme, setAcme] = useState<AcmeIpCertSettings>({
    enabled: false,
    ip_address: "",
    email: "",
    directory_url: "",
    profile: "shortlived",
    challenge_type: "http-01",
  });
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    API.getNetworkConfig()
      .then(setNetwork)
      .catch(() => setNetwork(null));
    API.getAcmeIpCert()
      .then((cfg) =>
        setAcme({
          enabled: cfg.enabled,
          ip_address: cfg.ip_address ?? "",
          email: cfg.email ?? "",
          directory_url: cfg.directory_url ?? "",
          profile: cfg.profile || "shortlived",
          challenge_type: cfg.challenge_type || "http-01",
        }),
      )
      .catch(() => {});
  }, [API]);

  const handleSaveAcme = async () => {
    setSaving(true);
    setError(null);
    setSaved(false);
    try {
      await API.setAcmeIpCert({
        enabled: acme.enabled,
        ip_address: acme.ip_address?.trim() || null,
        email: acme.email?.trim() || null,
        directory_url: acme.directory_url?.trim() || null,
        profile: "shortlived",
        challenge_type: acme.challenge_type,
      });
      setSaved(true);
    } catch (e: unknown) {
      setError(
        e instanceof Error
          ? e.message
          : "Failed to save IP certificate settings",
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="py-2">
      <InfoRow label="API URL" value={window.location.origin} />
      <InfoRow label="Swagger UI" value="/swagger/" />
      <InfoRow
        label="Reported bind"
        value={network?.http_api_listen || "unavailable"}
      />
      <RestartNotes tab="http-api" />
      <div className="mt-4 text-secondary text-xs">
        The HTTP API bind address is fixed at startup (--http-api-listen-addr)
        and is shown here only. It cannot be changed from the web UI, so a
        bind-address change cannot turn authentication off or expose this page.
      </div>

      <div className="mt-6 border-t border-divider pt-4">
        <div className="text-sm font-medium mb-2">
          Let&apos;s Encrypt IP Address Certificate (shortlived)
        </div>
        <label className="flex items-center gap-2 text-sm mb-3 cursor-pointer">
          <input
            type="checkbox"
            checked={acme.enabled}
            onChange={(e) => {
              setAcme((prev) => ({ ...prev, enabled: e.target.checked }));
              setSaved(false);
            }}
          />
          <span>{settingLabel("acme-ip-cert-enabled")}</span>
        </label>

        <div className="grid gap-3 max-w-md">
          <div>
            <label className="block text-xs text-secondary mb-1">
              IP address (IPv4 or IPv6)
            </label>
            <input
              type="text"
              className={settingInputClass}
              placeholder="203.0.113.10"
              value={acme.ip_address ?? ""}
              onChange={(e) => {
                setAcme((prev) => ({ ...prev, ip_address: e.target.value }));
                setSaved(false);
              }}
            />
          </div>

          <div>
            <label className="block text-xs text-secondary mb-1">
              Challenge type
            </label>
            <select
              className={settingSelectClass}
              value={acme.challenge_type}
              onChange={(e) => {
                setAcme((prev) => ({
                  ...prev,
                  challenge_type: e.target.value as "http-01" | "tls-alpn-01",
                }));
                setSaved(false);
              }}
            >
              <option value="http-01">http-01</option>
              <option value="tls-alpn-01">tls-alpn-01</option>
            </select>
          </div>

          <div>
            <label className="block text-xs text-secondary mb-1">
              Contact email (optional)
            </label>
            <input
              type="email"
              className={settingInputClass}
              placeholder="admin@example.com"
              value={acme.email ?? ""}
              onChange={(e) => {
                setAcme((prev) => ({ ...prev, email: e.target.value }));
                setSaved(false);
              }}
            />
          </div>

          <div>
            <label className="block text-xs text-secondary mb-1">
              ACME directory URL (optional)
            </label>
            <input
              type="text"
              className={settingInputClass}
              placeholder="https://acme-v02.api.letsencrypt.org/directory"
              value={acme.directory_url ?? ""}
              onChange={(e) => {
                setAcme((prev) => ({ ...prev, directory_url: e.target.value }));
                setSaved(false);
              }}
            />
          </div>

          <div className="flex items-center gap-3 pt-1">
            <button
              type="button"
              className={saveButtonClass}
              disabled={saving}
              onClick={handleSaveAcme}
            >
              {saving ? "Saving..." : "Save IP certificate settings"}
            </button>
            {saved && (
              <span className="text-xs text-emerald-500">Saved</span>
            )}
            {error && <span className="text-xs text-red-500">{error}</span>}
          </div>
        </div>
        <div className="mt-2 text-secondary text-xs">
          Requests use the <code>shortlived</code> ACME profile (~6-day
          lifetime). Only <code>http-01</code> and <code>tls-alpn-01</code>{" "}
          challenges are permitted for IP identifiers.
        </div>
      </div>
    </div>
  );
};
