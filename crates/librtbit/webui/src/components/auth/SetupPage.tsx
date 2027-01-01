import React, { useState } from "react";
import { AuthAPI, TokenResponse } from "../../http-api";
import { useAuthStore } from "../../stores/authStore";
// @ts-expect-error - SVG import handled by vite-plugin-svgr
import Logo from "../../../assets/logo.svg?react";

function detectHostIp(): string {
  const raw = window.location.hostname.replace(/^\[|\]$/g, "").trim();
  if (raw.includes(":") || /^\d{1,3}(\.\d{1,3}){3}$/.test(raw)) {
    return raw;
  }
  return "";
}

export const SetupPage: React.FC = () => {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  // The desktop app injects the token into its own webview; in a browser this is absent.
  const [setupToken, setSetupToken] = useState(
    () =>
      (window as unknown as { __RTBIT_SETUP_TOKEN__?: string })
        .__RTBIT_SETUP_TOKEN__ ?? "",
  );
  const [enableAcme, setEnableAcme] = useState(false);
  const [acmeIp, setAcmeIp] = useState(() => detectHostIp());
  const [acmeEmail, setAcmeEmail] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const setTokens = useAuthStore((s) => s.setTokens);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setStatusMsg(null);

    if (password !== confirmPassword) {
      setError("Passwords do not match");
      return;
    }

    if (password.length < 4) {
      setError("Password must be at least 4 characters");
      return;
    }

    if (enableAcme && !acmeIp.trim()) {
      setError("IP address is required to enable Let's Encrypt");
      return;
    }

    setLoading(true);
    try {
      const tokens: TokenResponse = await AuthAPI.setup(
        username,
        password,
        setupToken.trim(),
      );

      if (enableAcme) {
        setStatusMsg("Requesting Let's Encrypt IP certificate...");
        const resp = await fetch("/session/acme_ip_cert", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${tokens.access_token}`,
          },
          body: JSON.stringify({
            enabled: true,
            ip_address: acmeIp.trim(),
            email: acmeEmail.trim() || null,
            profile: "shortlived",
            challenge_type: "http-01",
          }),
        });
        if (!resp.ok) {
          const text = await resp.text().catch(() => "");
          setError(
            text ||
              "Account created, but failed to save Let's Encrypt settings",
          );
          setTokens(tokens.access_token, tokens.refresh_token, tokens.expires_in);
          return;
        }
        // Poll until the certificate is active, then switch to HTTPS.
        for (let i = 0; i < 30; i++) {
          await new Promise((r) => setTimeout(r, 2000));
          const statusResp = await fetch("/session/acme_ip_cert", {
            headers: {
              Authorization: `Bearer ${tokens.access_token}`,
            },
          }).catch(() => null);
          if (!statusResp?.ok) continue;
          const cfg = await statusResp.json().catch(() => null);
          const state = cfg?.status?.state;
          if (state === "active") {
            if (window.location.protocol === "http:") {
              window.location.href = window.location.href.replace(
                /^http:/,
                "https:",
              );
              return;
            }
            break;
          }
          if (state === "error") {
            setError(
              cfg?.status?.last_error ||
                "Account created, but Let's Encrypt issuance failed",
            );
            setTokens(tokens.access_token, tokens.refresh_token, tokens.expires_in);
            return;
          }
        }
      }
      setTokens(tokens.access_token, tokens.refresh_token, tokens.expires_in);
    } catch (err: any) {
      setError(err.message || "Setup failed");
    } finally {
      setLoading(false);
      setStatusMsg(null);
    }
  };

  const inputClass =
    "w-full px-3 py-2 bg-surface border border-divider rounded text-text placeholder:text-tertiary focus-ring focus:border-primary";

  return (
    <div className="bg-surface h-dvh flex items-center justify-center">
      <div className="bg-surface-raised shadow-lg rounded-lg p-8 w-full max-w-sm">
        <div className="flex flex-col items-center mb-6">
          <Logo className="w-12 h-12 mb-2" alt="RustTorrent" />
          <h1 className="text-2xl font-bold">RustTorrent</h1>
          <p className="text-secondary text-sm mt-1">First-time setup</p>
          <p className="text-tertiary text-xs mt-2 text-center">
            Create a username and password to secure your RustTorrent instance.
          </p>
        </div>

        <form onSubmit={handleSubmit} className="space-y-4">
          {error && (
            <div className="bg-error-bg/10 border border-error-bg text-error rounded px-3 py-2 text-sm">
              {error}
            </div>
          )}

          <div>
            <label className="block text-sm font-medium text-secondary mb-1">
              Setup token
            </label>
            <input
              type="text"
              value={setupToken}
              onChange={(e) => setSetupToken(e.target.value)}
              className={inputClass}
              placeholder="Paste the token from the rtbit log"
              autoComplete="off"
              spellCheck={false}
              autoFocus
              required
            />
            <p className="text-tertiary text-xs mt-1">
              Printed in the rtbit server log at startup (for example{" "}
              <code>docker logs</code>).
            </p>
          </div>

          <div>
            <label className="block text-sm font-medium text-secondary mb-1">
              Username
            </label>
            <input
              type="text"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              className={inputClass}
              placeholder="Choose a username"
              autoComplete="username"
              required
            />
          </div>

          <div>
            <label className="block text-sm font-medium text-secondary mb-1">
              Password
            </label>
            <input
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              className={inputClass}
              placeholder="Choose a password"
              autoComplete="new-password"
              required
            />
          </div>

          <div>
            <label className="block text-sm font-medium text-secondary mb-1">
              Confirm Password
            </label>
            <input
              type="password"
              value={confirmPassword}
              onChange={(e) => setConfirmPassword(e.target.value)}
              className={inputClass}
              placeholder="Confirm your password"
              autoComplete="new-password"
              required
            />
          </div>

          <div className="border-t border-divider pt-3">
            <label className="flex items-center gap-2 text-sm cursor-pointer">
              <input
                type="checkbox"
                checked={enableAcme}
                onChange={(e) => setEnableAcme(e.target.checked)}
              />
              <span>Enable Let&apos;s Encrypt HTTPS (IP certificate)</span>
            </label>
            {enableAcme && (
              <div className="mt-3 space-y-3">
                <div>
                  <label className="block text-xs font-medium text-secondary mb-1">
                    Public IP (IPv4 or IPv6)
                  </label>
                  <input
                    type="text"
                    value={acmeIp}
                    onChange={(e) => setAcmeIp(e.target.value)}
                    className={inputClass}
                    placeholder="203.0.113.10"
                    required
                  />
                </div>
                <div>
                  <label className="block text-xs font-medium text-secondary mb-1">
                    Contact email (optional)
                  </label>
                  <input
                    type="email"
                    value={acmeEmail}
                    onChange={(e) => setAcmeEmail(e.target.value)}
                    className={inputClass}
                    placeholder="admin@example.com"
                  />
                </div>
                <p className="text-tertiary text-xs">
                  Uses the <code>shortlived</code> ACME profile over HTTP/1.1
                  with <code>http-01</code> validation (requires port 80
                  reachable). Automatically switches to HTTPS when ready.
                </p>
              </div>
            )}
          </div>

          {statusMsg && (
            <div className="text-xs text-secondary text-center">{statusMsg}</div>
          )}

          <button
            type="submit"
            disabled={
              loading || !setupToken || !username || !password || !confirmPassword
            }
            className="w-full py-2 bg-primary-bg text-white rounded font-medium hover:bg-primary-bg-hover disabled:opacity-50 transition-colors cursor-pointer disabled:cursor-not-allowed focus-ring"
          >
            {loading ? statusMsg || "Creating account..." : "Create Account"}
          </button>
        </form>
      </div>
    </div>
  );
};
