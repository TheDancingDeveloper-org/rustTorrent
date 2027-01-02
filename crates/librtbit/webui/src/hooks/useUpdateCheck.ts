import { useCallback, useEffect, useState } from "react";
import {
  UpdateInfo,
  checkForUpdate,
  loadDismissedVersion,
  saveDismissedVersion,
} from "../helper/updateCheck";

export interface UseUpdateCheckResult {
  update: UpdateInfo | null;
  dismissed: boolean;
  dismiss: () => void;
}

export function useUpdateCheck(
  currentVersion: string,
  enabled: boolean,
): UseUpdateCheckResult {
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [dismissedVersion, setDismissedVersion] = useState<string | null>(() =>
    loadDismissedVersion(),
  );

  useEffect(() => {
    if (!enabled || !currentVersion) {
      setUpdate(null);
      return;
    }

    const controller = new AbortController();
    let cancelled = false;

    void checkForUpdate(currentVersion, { signal: controller.signal }).then(
      (result) => {
        if (!cancelled) {
          setUpdate(result);
        }
      },
    );

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [currentVersion, enabled]);

  const dismiss = useCallback(() => {
    if (!update) return;
    saveDismissedVersion(update.version);
    setDismissedVersion(update.version);
  }, [update]);

  return {
    update,
    dismissed: update !== null && dismissedVersion === update.version,
    dismiss,
  };
}
