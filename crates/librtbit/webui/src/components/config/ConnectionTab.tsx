import React, { useCallback, useContext, useEffect, useState } from "react";
import { useStatsStore } from "../../stores/statsStore";
import { APIContext } from "../../context";
import { RestartNotes } from "./SettingNotes";
import { settingLabel } from "./settingsRegistry";
import { NetworkSettingsForm } from "./NetworkSettingsForm";
import { Fieldset } from "../forms/Fieldset";
import { SettingRow } from "../forms/SettingRow";
import {
  settingSelectClass,
  settingValueClass,
} from "../forms/settingRowStyles";
import {
  ConnectionStatSingle,
  ConnectionStatsPerFamily,
  NetworkConfig,
} from "../../api-types";
import {
  ENCRYPTION_HELP,
  ENCRYPTION_MODES,
  EncryptionModeName,
  MIXED_MODES,
  MIXED_MODE_HELP,
  MIXED_MODE_LABELS,
  PEER_TRANSPORTS,
  PEER_TRANSPORT_LABELS,
  parseEncryption,
  parseMixedMode,
  parsePeerTransport,
} from "../../helper/networkSettings";

const headerCell = "pb-1 px-2";
const numericCell = "px-2 text-right text-text tabular-nums";

const ConnectionRow = ({
  protocol,
  family,
  stat,
}: {
  protocol: string;
  family: string;
  stat: ConnectionStatSingle;
}) => {
  // Skip rows where there's no activity at all
  if (stat.attempts === 0 && stat.successes === 0 && stat.errors === 0) {
    return null;
  }

  return (
    <tr className="border-t border-divider">
      <td className="px-2 py-0.5 text-text font-medium">{protocol}</td>
      <td className="px-2 py-0.5 text-text">{family}</td>
      <td className={numericCell}>{stat.attempts.toLocaleString()}</td>
      <td className={numericCell}>{stat.successes.toLocaleString()}</td>
      <td className={numericCell}>{stat.errors.toLocaleString()}</td>
    </tr>
  );
};

const ProtocolRows = ({
  protocol,
  stats,
}: {
  protocol: string;
  stats: ConnectionStatsPerFamily;
}) => (
  <>
    <ConnectionRow protocol={protocol} family="IPv4" stat={stats.v4} />
    <ConnectionRow protocol={protocol} family="IPv6" stat={stats.v6} />
  </>
);

const yesNo = (value: boolean) => (value ? "On" : "Off");

// A read-only row: what the engine is running now
const StatusRow = ({
  label,
  value,
  description,
}: {
  label: string;
  value: string;
  description?: string;
}) => (
  <SettingRow label={label} description={description} control="compact">
    <span className={settingValueClass}>{value}</span>
  </SettingRow>
);

const NotReported = ({ label }: { label: string }) => (
  <StatusRow label={label} value="Not reported by this engine" />
);

// The encryption mode applies to new connections at once and is saved for the
// next start, so unlike the rest of this tab it needs no restart.
const EncryptionSetting: React.FC<{
  network: NetworkConfig;
  onSaved: () => void;
}> = ({ network, onSaved }) => {
  const API = useContext(APIContext);
  const running = parseEncryption(network.encryption);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (running === null) {
    return <NotReported label="Encryption" />;
  }
  const choose = (mode: EncryptionModeName) => {
    setSaving(true);
    setError(null);
    API.setNetworkConfig({ encryption: mode })
      .then(onSaved)
      .catch((err: unknown) =>
        setError(
          err instanceof Error ? err.message : "The server refused this mode.",
        ),
      )
      .finally(() => setSaving(false));
  };
  return (
    <SettingRow
      label={settingLabel("encryption-mode")}
      htmlFor="encryption_mode"
      setting="encryption-mode"
      description={
        <>
          {ENCRYPTION_HELP[running]} A change applies to new connections only;
          existing connections keep their mode.
          {network.can_save === false &&
            " Session persistence is off, so it is not kept across a restart."}
        </>
      }
      footer={error && <span className="text-error">{error}</span>}
    >
      <select
        id="encryption_mode"
        className={settingSelectClass}
        value={running}
        disabled={saving}
        onChange={(e) => {
          const mode = parseEncryption(e.target.value);
          if (mode !== null) choose(mode);
        }}
      >
        {ENCRYPTION_MODES.map((mode) => (
          <option key={mode} value={mode}>
            {mode}
          </option>
        ))}
      </select>
    </SettingRow>
  );
};

// A select that posts one network field. `live` settings apply at once;
// the others are saved for the next start.
function useNetworkWrite(onSaved: () => void) {
  const API = useContext(APIContext);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const write = (body: Parameters<typeof API.setNetworkConfig>[0]) => {
    setSaving(true);
    setError(null);
    API.setNetworkConfig(body)
      .then(onSaved)
      .catch((err: unknown) =>
        setError(
          err instanceof Error ? err.message : "The server refused this value.",
        ),
      )
      .finally(() => setSaving(false));
  };
  return { saving, error, write };
}

// Peer transport is chosen at startup: the saved value applies at the next start.
const PeerTransportSetting: React.FC<{
  network: NetworkConfig;
  onSaved: () => void;
}> = ({ network, onSaved }) => {
  const running = parsePeerTransport(network.peer_transport);
  const saved = parsePeerTransport(network.pending?.peer_transport) ?? running;
  const { saving, error, write } = useNetworkWrite(onSaved);
  if (running === null || saved === null) {
    return <NotReported label="Peer transport" />;
  }
  return (
    <SettingRow
      label={settingLabel("peer-transport")}
      htmlFor="peer_transport"
      setting="peer-transport"
      description={
        <>
          Running: {PEER_TRANSPORT_LABELS[running]}.{" "}
          {saved !== running && "The saved value applies at the next start. "}
          uTP runs over UDP on the listen port. With a proxy set, only TCP is
          used.
          {network.can_save === false &&
            " Session persistence is off, so this can only be set with --peer-transport."}
        </>
      }
      footer={error && <span className="text-error">{error}</span>}
    >
      <select
        id="peer_transport"
        className={settingSelectClass}
        value={saved}
        disabled={saving || network.can_save === false}
        onChange={(e) => {
          const t = parsePeerTransport(e.target.value);
          if (t !== null) write({ peer_transport: t });
        }}
      >
        {PEER_TRANSPORTS.map((t) => (
          <option key={t} value={t}>
            {PEER_TRANSPORT_LABELS[t]}
          </option>
        ))}
      </select>
    </SettingRow>
  );
};

// Mixed mode applies to the rate limits at once and is saved for the next start.
const MixedModeSetting: React.FC<{
  network: NetworkConfig;
  onSaved: () => void;
}> = ({ network, onSaved }) => {
  const running = parseMixedMode(network.mixed_mode);
  const { saving, error, write } = useNetworkWrite(onSaved);
  if (running === null) {
    return <NotReported label="TCP/uTP mixed mode" />;
  }
  return (
    <SettingRow
      label={settingLabel("mixed-mode")}
      htmlFor="mixed_mode"
      setting="mixed-mode"
      description={
        <>
          {MIXED_MODE_HELP[running]} Applies at once.
          {network.can_save === false &&
            " Session persistence is off, so it is not kept across a restart."}
        </>
      }
      footer={error && <span className="text-error">{error}</span>}
    >
      <select
        id="mixed_mode"
        className={settingSelectClass}
        value={running}
        disabled={saving}
        onChange={(e) => {
          const m = parseMixedMode(e.target.value);
          if (m !== null) write({ mixed_mode: m });
        }}
      >
        {MIXED_MODES.map((m) => (
          <option key={m} value={m}>
            {MIXED_MODE_LABELS[m]}
          </option>
        ))}
      </select>
    </SettingRow>
  );
};

export const ConnectionTab: React.FC = () => {
  const stats = useStatsStore((state) => state.stats);
  const conns = stats.connections;
  const API = useContext(APIContext);
  const [network, setNetwork] = useState<NetworkConfig | null>(null);
  const noConnections = [conns.tcp, conns.utp, conns.socks].every((f) =>
    [f.v4, f.v6].every(
      (s) => s.attempts === 0 && s.successes === 0 && s.errors === 0,
    ),
  );

  const load = useCallback(() => {
    API.getNetworkConfig()
      .then(setNetwork)
      .catch(() => setNetwork(null));
  }, [API]);
  useEffect(load, [load]);

  return (
    <div className="py-2 xl:columns-2 xl:gap-8 [&>*]:break-inside-avoid">
      <p className="text-secondary text-sm mb-1">
        Connection statistics from the current session.
      </p>
      <table className="w-full text-sm">
        <thead>
          <tr className="text-tertiary text-left">
            <th className={headerCell}>Protocol</th>
            <th className={headerCell}>Family</th>
            <th className={`${headerCell} text-right`}>Attempts</th>
            <th className={`${headerCell} text-right`}>Successes</th>
            <th className={`${headerCell} text-right`}>Errors</th>
          </tr>
        </thead>
        <tbody>
          <ProtocolRows protocol="TCP" stats={conns.tcp} />
          <ProtocolRows protocol="uTP" stats={conns.utp} />
          <ProtocolRows protocol="SOCKS" stats={conns.socks} />
          {noConnections && (
            <tr>
              <td colSpan={5} className="py-3 text-tertiary">
                No connection attempts yet.
              </td>
            </tr>
          )}
        </tbody>
      </table>
      <Fieldset label="Running now" className="mt-3">
        <StatusRow
          label="Listen address"
          value={
            network
              ? `${network.listen_ip ?? "not listening"}:${network.listen_port ?? ""}`
              : "unavailable"
          }
        />
        <StatusRow
          label="UPnP port forward"
          value={network ? yesNo(network.upnp_port_forward) : "unavailable"}
        />
        <StatusRow
          label="Peer exchange"
          description="Always on; there is no switch for it."
          value={network ? (network.pex_enabled ? "On" : "Off") : "unavailable"}
        />
      </Fieldset>

      <Fieldset label="Peer connections">
        {network ? (
          <>
            <EncryptionSetting network={network} onSaved={load} />
            <PeerTransportSetting network={network} onSaved={load} />
            <MixedModeSetting network={network} onSaved={load} />
          </>
        ) : (
          <>
            <StatusRow label="Encryption" value="unavailable" />
            <StatusRow label="Peer transport" value="unavailable" />
            <StatusRow label="TCP/uTP mixed mode" value="unavailable" />
          </>
        )}
      </Fieldset>

      {network && (
        <Fieldset label="Peer listener">
          <p className="text-sm leading-snug text-secondary mb-1">
            Saved values apply at the next start and replace the --listen-ip,
            --listen-port and --disable-upnp-port-forward flags.
          </p>
          <NetworkSettingsForm
            network={network}
            fields={["listen", "upnp"]}
            onSaved={load}
          />
        </Fieldset>
      )}
      <RestartNotes tab="connections" />
      <div className="mt-1 text-secondary text-xs">
        The web UI bind address is not editable here.
      </div>
    </div>
  );
};
