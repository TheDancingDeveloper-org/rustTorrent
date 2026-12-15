import React, { type ReactNode } from "react";

export type StatusTone = "success" | "warning" | "error";

// A tinted pill: the status text colour over a light tint of its fill, never
// over the solid fill, so it reads in both themes (statusContrast.test.mjs).
const TONES: Record<StatusTone, string> = {
  success: "bg-success-bg/15 text-success ring-success/40",
  warning: "bg-warning-bg/15 text-warning ring-warning/40",
  error: "bg-error-bg/15 text-error ring-error/40",
};

export const StatusBadge: React.FC<{
  tone: StatusTone;
  children: ReactNode;
}> = ({ tone, children }) => (
  <span
    className={`inline-flex items-center text-xs font-medium px-1.5 py-0.5 rounded ring-1 ring-inset whitespace-nowrap ${TONES[tone]}`}
  >
    {children}
  </span>
);
