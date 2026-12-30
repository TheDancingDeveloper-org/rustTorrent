import React, { useCallback, useEffect, useRef, useState } from "react";
import { FaCheck, FaCopy, FaTrash } from "react-icons/fa";
import { settingLabel } from "./settingsRegistry";
import {
  ApiKeyInfo,
  ApiKeyRole,
  AuthAPI,
  CreatedApiKey,
} from "../../http-api";
import { useAuthStore } from "../../stores/authStore";
import { formatUnixDate } from "../../helper/formatUnixDate";
import { Button } from "../buttons/Button";
import { Modal } from "../modal/Modal";
import { ModalBody } from "../modal/ModalBody";
import { ModalFooter } from "../modal/ModalFooter";
import { Spinner } from "../Spinner";
import { Fieldset } from "../forms/Fieldset";
import { SettingRow } from "../forms/SettingRow";
import {
  saveButtonClass,
  settingInputClass,
  settingSelectClass,
} from "../forms/settingRowStyles";

const roleLabel = (role: ApiKeyRole): string =>
  role === "admin" ? "Admin" : "Read-only";

export interface UncopiedKey {
  name: string;
  discard: () => void;
}

export interface SecurityTabProps {
  // Called with the new key while it is shown but not copied, else with null
  onUncopiedKeyChange?: (key: UncopiedKey | null) => void;
}

export const SecurityTab: React.FC<SecurityTabProps> = ({
  onUncopiedKeyChange,
}) => {
  const [currentPassword, setCurrentPassword] = useState("");
  const [newUsername, setNewUsername] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [success, setSuccess] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const [apiKeys, setApiKeys] = useState<ApiKeyInfo[]>([]);
  const [keysLoading, setKeysLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [keysError, setKeysError] = useState<string | null>(null);
  const [newKeyName, setNewKeyName] = useState("");
  const [newKeyRole, setNewKeyRole] = useState<ApiKeyRole>("read_only");
  const [creatingKey, setCreatingKey] = useState(false);
  const [createdKey, setCreatedKey] = useState<CreatedApiKey | null>(null);
  // Whether the key was ever copied; copiedKey only drives the brief "Copied"
  const [createdKeyCopied, setCreatedKeyCopied] = useState(false);
  const [copiedKey, setCopiedKey] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const [revokeTarget, setRevokeTarget] = useState<ApiKeyInfo | null>(null);
  const [revokingId, setRevokingId] = useState<string | null>(null);
  const createdKeyInputRef = useRef<HTMLInputElement | null>(null);

  const authState = useAuthStore((s) => s.state);

  const loadApiKeys = useCallback(async () => {
    setKeysLoading(true);
    setListError(null);
    try {
      const list = await AuthAPI.listApiKeys();
      setApiKeys(list);
    } catch (err: unknown) {
      setListError(
        err instanceof Error ? err.message : "Failed to load API keys",
      );
    } finally {
      setKeysLoading(false);
    }
  }, []);

  useEffect(() => {
    // Not on mere absence of "no_auth": the mock UI has no session or backend
    if (authState === "authenticated") {
      loadApiKeys();
    }
  }, [authState, loadApiKeys]);

  useEffect(() => {
    if (!onUncopiedKeyChange || !createdKey || createdKeyCopied) return;
    onUncopiedKeyChange({
      name: createdKey.name,
      discard: () => setCreatedKey(null),
    });
    return () => onUncopiedKeyChange(null);
  }, [createdKey, createdKeyCopied, onUncopiedKeyChange]);

  const handleSave = async () => {
    setError(null);
    setSuccess(null);

    if (!currentPassword) {
      setError("Current password is required");
      return;
    }

    if (newPassword && newPassword !== confirmPassword) {
      setError("New passwords do not match");
      return;
    }

    if (newPassword && newPassword.length < 4) {
      setError("New password must be at least 4 characters");
      return;
    }

    if (!newUsername && !newPassword) {
      setError("Enter a new username or password to change");
      return;
    }

    setSaving(true);
    try {
      await AuthAPI.changeCredentials(
        currentPassword,
        newUsername || undefined,
        newPassword || undefined,
      );
      setSuccess("Credentials updated successfully");
      setCurrentPassword("");
      setNewUsername("");
      setNewPassword("");
      setConfirmPassword("");
    } catch (err: unknown) {
      setError(
        err instanceof Error ? err.message : "Failed to change credentials",
      );
    } finally {
      setSaving(false);
    }
  };

  const handleCreateKey = async () => {
    setKeysError(null);
    const trimmed = newKeyName.trim();
    if (!trimmed) {
      setKeysError("API key name is required");
      return;
    }
    if (trimmed.length > 64) {
      setKeysError("API key name must be 1 to 64 characters");
      return;
    }

    setCreatingKey(true);
    try {
      const created = await AuthAPI.createApiKey(trimmed, newKeyRole);
      setCreatedKey(created);
      setCreatedKeyCopied(false);
      setCopiedKey(false);
      setCopyFailed(false);
      setNewKeyName("");
      if (listError) {
        // The other keys are unknown, so appending would show a partial list
        void loadApiKeys();
        return;
      }
      setApiKeys((prev) => [
        ...prev,
        {
          id: created.id,
          name: created.name,
          role: created.role,
          created_at: created.created_at,
        },
      ]);
    } catch (err: unknown) {
      setKeysError(
        err instanceof Error ? err.message : "Failed to create API key",
      );
    } finally {
      setCreatingKey(false);
    }
  };

  const handleCopyKey = async () => {
    if (!createdKey) return;
    let copied: boolean;
    try {
      await navigator.clipboard.writeText(createdKey.key);
      copied = true;
    } catch {
      // No clipboard API over plain HTTP, which is how most LAN installs are
      // reached: copy the selected field instead.
      createdKeyInputRef.current?.select();
      copied = document.execCommand("copy");
    }
    setCopyFailed(!copied);
    setCopiedKey(copied);
    if (copied) {
      setCreatedKeyCopied(true);
      setTimeout(() => setCopiedKey(false), 2000);
    }
  };

  const handleRevokeKey = async (id: string) => {
    setKeysError(null);
    setRevokingId(id);
    try {
      await AuthAPI.deleteApiKey(id);
      setApiKeys((prev) => prev.filter((k) => k.id !== id));
      setCreatedKey((prev) => (prev?.id === id ? null : prev));
    } catch (err: unknown) {
      setKeysError(
        err instanceof Error ? err.message : "Failed to revoke API key",
      );
      // It may already have been revoked elsewhere
      void loadApiKeys();
    } finally {
      setRevokingId(null);
      setRevokeTarget(null);
    }
  };

  const closeRevokeDialog = () => {
    // The request can't be taken back once it is sent
    if (!revokingId) setRevokeTarget(null);
  };

  const inputClass = settingInputClass;

  if (authState === "no_auth") {
    return (
      <div className="space-y-3 py-2">
        <div className="text-secondary text-sm">
          Authentication is not enabled. Set{" "}
          <code className="text-xs bg-surface px-1 py-0.5 rounded">
            RTBIT_HTTP_BASIC_AUTH_USERPASS
          </code>{" "}
          or use the first-boot setup to enable it.
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-4 py-2">
      {error && (
        <div
          role="alert"
          className="bg-error-bg/10 border border-error/40 text-error rounded px-3 py-2 text-sm"
        >
          {error}
        </div>
      )}
      {success && (
        <div
          role="status"
          className="bg-success-bg/10 border border-success/40 text-success rounded px-3 py-2 text-sm"
        >
          {success}
        </div>
      )}

      <Fieldset label="Confirm it's you">
        <SettingRow
          label={settingLabel("current-password")}
          htmlFor="current_password"
          setting="current-password"
        >
          <input
            id="current_password"
            type="password"
            value={currentPassword}
            onChange={(e) => setCurrentPassword(e.target.value)}
            className={inputClass}
            placeholder="Enter current password"
            autoComplete="current-password"
          />
        </SettingRow>
      </Fieldset>

      <Fieldset label="New credentials">
        <SettingRow
          label={settingLabel("new-username")}
          htmlFor="new_username"
          setting="new-username"
        >
          <input
            id="new_username"
            type="text"
            value={newUsername}
            onChange={(e) => setNewUsername(e.target.value)}
            className={inputClass}
            placeholder="Leave blank to keep current"
            autoComplete="username"
          />
        </SettingRow>

        <SettingRow
          label={settingLabel("new-password")}
          htmlFor="new_password"
          setting="new-password"
        >
          <input
            id="new_password"
            type="password"
            value={newPassword}
            onChange={(e) => setNewPassword(e.target.value)}
            className={inputClass}
            placeholder="Leave blank to keep current"
            autoComplete="new-password"
          />
        </SettingRow>

        <SettingRow
          label={settingLabel("confirm-password")}
          htmlFor="confirm_password"
          setting="confirm-password"
        >
          <input
            id="confirm_password"
            type="password"
            value={confirmPassword}
            onChange={(e) => setConfirmPassword(e.target.value)}
            className={inputClass}
            placeholder="Confirm new password"
            autoComplete="new-password"
            disabled={!newPassword}
          />
        </SettingRow>
      </Fieldset>

      <div className="pt-3 border-t border-divider">
        <button
          onClick={handleSave}
          disabled={saving || !currentPassword}
          className={saveButtonClass}
        >
          {saving ? "Saving..." : "Update Credentials"}
        </button>
      </div>

      <div className="pt-4 border-t border-divider space-y-3">
        <p className="text-xs text-secondary">
          Use API keys to authenticate scripts and external tools with{" "}
          <code className="text-xs bg-surface px-1 py-0.5 rounded">
            Authorization: Bearer rtb_...
          </code>
          . Only a hash is stored, so each key is shown once when created.
        </p>

        {keysError && (
          <div
            role="alert"
            className="bg-error-bg/10 border border-error/40 text-error rounded px-3 py-2 text-sm"
          >
            {keysError}
          </div>
        )}

        {createdKey && (
          <div
            role="status"
            className="bg-success-bg/10 border border-success/40 rounded px-3 py-3 space-y-2"
          >
            <div className="flex items-start justify-between gap-2">
              <div className="text-sm font-medium text-success">
                API key &ldquo;{createdKey.name}&rdquo; created
              </div>
              <button
                type="button"
                onClick={() => {
                  setCreatedKey(null);
                  setCopiedKey(false);
                }}
                className="text-xs text-secondary hover:text-text cursor-pointer focus-ring rounded px-1"
              >
                Dismiss
              </button>
            </div>
            <div className="flex items-center gap-2">
              <input
                ref={createdKeyInputRef}
                type="text"
                readOnly
                value={createdKey.key}
                aria-label="Newly created API key"
                className={`${inputClass} font-mono text-xs`}
                onFocus={(e) => e.currentTarget.select()}
                onCopy={(e) => {
                  // Copying the whole key by hand counts too
                  const field = e.currentTarget;
                  if (
                    field.selectionStart === 0 &&
                    field.selectionEnd === field.value.length
                  ) {
                    setCreatedKeyCopied(true);
                  }
                }}
              />
              <button
                type="button"
                onClick={handleCopyKey}
                className="shrink-0 inline-flex items-center gap-1.5 px-3 py-1.5 text-sm font-medium rounded border border-divider-strong bg-surface-raised text-text hover:bg-surface cursor-pointer transition-colors focus-ring"
                title="Copy to clipboard"
              >
                {copiedKey ? (
                  <>
                    <FaCheck className="w-3.5 h-3.5 text-success" />
                    Copied
                  </>
                ) : (
                  <>
                    <FaCopy className="w-3.5 h-3.5 text-secondary" />
                    Copy
                  </>
                )}
              </button>
            </div>
            <p className="text-xs text-secondary">
              Copy this key now. It will not be shown again.
            </p>
            {copyFailed && (
              <p role="alert" className="text-xs text-error">
                Could not copy automatically. The key is selected: press Ctrl+C
                or Cmd+C.
              </p>
            )}
          </div>
        )}

        <Fieldset label="API keys">
          <SettingRow
            label={settingLabel("api-key-name")}
            htmlFor="api_key_name"
            setting="api-key-name"
          >
            <input
              id="api_key_name"
              type="text"
              value={newKeyName}
              onChange={(e) => setNewKeyName(e.target.value)}
              maxLength={64}
              className={inputClass}
              placeholder="e.g. Browser userscript"
            />
          </SettingRow>

          <SettingRow
            label={settingLabel("api-key-role")}
            htmlFor="api_key_role"
            setting="api-key-role"
          >
            <select
              id="api_key_role"
              value={newKeyRole}
              onChange={(e) => setNewKeyRole(e.target.value as ApiKeyRole)}
              className={settingSelectClass}
            >
              <option value="read_only">Read-only (GET/HEAD/OPTIONS)</option>
              <option value="admin">Admin (full access)</option>
            </select>
          </SettingRow>

          <div className="pt-2">
            <button
              type="button"
              onClick={handleCreateKey}
              disabled={creatingKey || !newKeyName.trim()}
              className={saveButtonClass}
            >
              {creatingKey ? "Creating..." : "Create API Key"}
            </button>
          </div>
        </Fieldset>

        <div className="space-y-1.5">
          <div className="text-xs font-semibold uppercase tracking-wide text-tertiary">
            Existing keys
          </div>
          {keysLoading ? (
            <div className="text-sm text-secondary py-2">Loading API keys...</div>
          ) : listError ? (
            <div
              role="alert"
              className="flex items-center justify-between gap-3 bg-error-bg/10 border border-error/40 text-error rounded px-3 py-2 text-sm"
            >
              <span className="min-w-0 break-words">
                Could not load API keys: {listError}
              </span>
              <button
                type="button"
                onClick={loadApiKeys}
                className="shrink-0 underline cursor-pointer focus-ring rounded px-1"
              >
                Retry
              </button>
            </div>
          ) : apiKeys.length === 0 ? (
            <div className="text-sm text-secondary py-2">
              No API keys created yet.
            </div>
          ) : (
            <div className="divide-y divide-divider border border-divider rounded bg-surface">
              {apiKeys.map((apiKey) => (
                <div
                  key={apiKey.id}
                  className="flex items-center justify-between gap-3 px-3 py-2 text-sm"
                >
                  <div className="min-w-0">
                    <div className="font-medium text-text truncate">
                      {apiKey.name}
                    </div>
                    <div className="text-xs text-tertiary">
                      {roleLabel(apiKey.role)} · Created{" "}
                      {formatUnixDate(apiKey.created_at)}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => setRevokeTarget(apiKey)}
                    disabled={revokingId === apiKey.id}
                    aria-label={`Revoke API key ${apiKey.name}`}
                    className="shrink-0 inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium rounded border border-error/40 text-error hover:bg-error-bg/10 disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer transition-colors focus-ring"
                  >
                    <FaTrash className="w-3 h-3" />
                    {revokingId === apiKey.id ? "Revoking..." : "Revoke"}
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>

      {revokeTarget && (
        <Modal
          isOpen
          onClose={closeRevokeDialog}
          title="Revoke API key"
          className="border border-divider-strong"
        >
          <ModalBody>
            <p className="text-text mb-3">
              Are you sure you want to revoke this API key?
            </p>
            <div className="rounded-md bg-surface-sunken p-3 text-text font-medium break-words">
              {revokeTarget.name}
            </div>
            <p className="text-secondary text-sm mt-3">
              It cannot be restored, and any script or app using it will stop
              working immediately.
            </p>
          </ModalBody>
          <ModalFooter>
            {revokingId && <Spinner />}
            <Button
              variant="cancel"
              onClick={closeRevokeDialog}
              disabled={revokingId !== null}
            >
              Cancel
            </Button>
            <Button
              variant="danger"
              onClick={() => handleRevokeKey(revokeTarget.id)}
              disabled={revokingId !== null}
            >
              {revokingId ? "Revoking..." : "Revoke API Key"}
            </Button>
          </ModalFooter>
        </Modal>
      )}
    </div>
  );
};
