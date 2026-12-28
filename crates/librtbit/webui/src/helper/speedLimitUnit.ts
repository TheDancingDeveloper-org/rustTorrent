// Unit conversion helpers for entering download and upload rate limits in
// Settings > Speed. The engine API always stores bytes per second; this module
// only converts values for display and input.

export const SPEED_LIMIT_UNITS = ["bps", "mbps"] as const;
export type SpeedLimitUnit = (typeof SPEED_LIMIT_UNITS)[number];

/** 1 Mbps (megabit per second) = 1,000,000 bits/s = 125,000 bytes/s. */
export const BYTES_PER_MEGABIT = 125_000;

export const SPEED_LIMIT_UNIT_LABELS: Record<SpeedLimitUnit, string> = {
  bps: "Bytes/s (B/s)",
  mbps: "Megabits/s (Mbps)",
};

export const SPEED_LIMIT_UNIT_KEY = "speed.limitUnit";

/** Format a bytes/s rate limit for the numeric input in the chosen unit. */
export function bpsToDisplayValue(
  bps: number | null | undefined,
  unit: SpeedLimitUnit,
): string {
  if (bps == null || bps <= 0) return "";
  if (unit === "mbps") {
    // Six places resolve a single byte per second (0.000008 Mbps).
    return String(parseFloat((bps / BYTES_PER_MEGABIT).toFixed(6)));
  }
  return String(bps);
}

/** Convert a numeric input value in the chosen unit back to integer bytes/s. */
export function displayValueToBps(
  value: number,
  unit: SpeedLimitUnit,
): number | null {
  if (!Number.isFinite(value) || value <= 0) return null;
  const bps = Math.round(unit === "mbps" ? value * BYTES_PER_MEGABIT : value);
  return bps > 0 ? bps : null;
}

/** Help description under the download/upload rate limit inputs. */
export function formatSpeedLimitHelp(
  bps: number | null | undefined,
  label: string,
  unit: SpeedLimitUnit,
  formatSize: (bytes: number) => string,
): string {
  const unitPhrase =
    unit === "mbps"
      ? "in megabits per second"
      : "to this number of bytes per second";
  const value = bps ?? 0;
  if (value > 0) {
    return `Limit total ${label} speed ${unitPhrase} (current ${formatSize(value)} per second)`;
  }
  return `Limit total ${label} speed ${unitPhrase} (currently disabled)`;
}
