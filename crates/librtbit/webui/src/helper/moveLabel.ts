import { MoveProgress } from "../api-types";

/** "Moving 25%", or just "Moving" when the size is unknown. */
export function moveLabel({ moved_bytes, total_bytes }: MoveProgress): string {
  if (total_bytes <= 0) return "Moving";
  const percent = Math.floor(
    (Math.min(moved_bytes, total_bytes) * 100) / total_bytes,
  );
  return `Moving ${percent}%`;
}
