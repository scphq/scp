export function wholeSecondBefore(offsetMs: number, now: () => number = Date.now): number {
  return Math.floor((now() - offsetMs) / 1000) * 1000;
}
