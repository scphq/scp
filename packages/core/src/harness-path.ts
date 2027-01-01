export const TRANSCRIPT_CHARS = 4096
export const runtimePlatform = (globalThis as { process?: { platform?: string } }).process?.platform ?? "unknown"

const DRIVE = /^[a-zA-Z]:[\\/]/
const DEVICE = /^(?:CON|PRN|AUX|NUL|(?:COM|LPT)[1-9¹²³]) *(?:\.|$)/i

/** Accepts drive-absolute paths on Windows and paths starting with `/` elsewhere. */
export function isHarnessPath(path: string, platform = runtimePlatform): boolean {
  return platform === "win32" ? DRIVE.test(path) : path.startsWith("/")
}

/** Accepts a drive-absolute `<session>.jsonl`. Excludes `:` and DOS device names in the session to avoid alternate data streams and devices. */
export function isWindowsTranscript(path: string, session: string): boolean {
  if (!DRIVE.test(path) || path.length > TRANSCRIPT_CHARS || /[\u0000-\u001f\u007f]/.test(path)) return false
  if (/[\\/:]/.test(session) || DEVICE.test(session)) return false
  const last = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"))
  return path.slice(last + 1) === `${session}.jsonl`
}

/** Checks for a drive root after resolving `..` and dropping trailing dots and spaces. */
export function isDriveRoot(path: string): boolean {
  if (!DRIVE.test(path)) return false
  let end = path.length
  while (path[end - 1] === " ") end--
  let depth = 0
  for (const part of path.slice(3, end).split(/[\\/]/)) {
    if (part === "..") depth = Math.max(0, depth - 1)
    else if (/[^. ]/.test(part)) depth++
  }
  return depth === 0
}
