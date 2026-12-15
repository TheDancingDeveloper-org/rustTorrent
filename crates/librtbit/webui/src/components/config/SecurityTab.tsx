import React, { useState } from "react";
import { settingLabel } from "./settingsRegistry";
import { AuthAPI } from "../../http-api";
import { useAuthStore } from "../../stores/authStore";
import { Fieldset } from "../forms/Fieldset";
import { SettingRow } from "../forms/SettingRow";
import { saveButtonClass, settingInputClass } from "../forms/settingRowStyles";

export const SecurityTab: React.FC = () => {
  const [currentPassword, setCurrentPassword] = useState("");
  const [newUsername, setNewUsername] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [success, setSuccess] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const authState = useAuthStore((s) => s.state);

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
    } catch (err: any) {
      setError(err.message || "Failed to change credentials");
    } finally {
      setSaving(false);
    }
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
    </div>
  );
};
