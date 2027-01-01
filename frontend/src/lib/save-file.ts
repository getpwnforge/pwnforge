// src/lib/save-file.ts

/** The longest name offered, in bytes: Chromium cancels a download past 247. */
const MAX_NAME_BYTES = 200;
/** Past this, what follows the last dot is not an extension worth keeping. */
const MAX_EXTENSION_BYTES = 20;
/** How long the browser has to open the file once asked to save it. */
const READ_MS = 60_000;

const bytesOf = (text: string) => new TextEncoder().encode(text).length;

/** The name cut before its extension when it is too long: `Filename::offered` in the backend. */
export function offeredName(name: string): string {
  if (bytesOf(name) <= MAX_NAME_BYTES) return name;
  const dot = name.lastIndexOf(".");
  const end = dot < 0 ? "" : name.slice(dot);
  const extension = bytesOf(end) <= MAX_EXTENSION_BYTES ? end : "";
  let room = MAX_NAME_BYTES - bytesOf(extension);
  let kept = "";
  for (const char of name) {
    room -= bytesOf(char);
    if (room < 0) break;
    kept += char;
  }
  return kept + extension;
}

/**
 * Has the browser save `content`, never open it: these files may be malware,
 * and a page among them would run on our origin. Hence the type, whatever the
 * answer said, on top of `download`.
 */
export function saveFile(content: Blob, name: string): void {
  const url = URL.createObjectURL(content.slice(0, content.size, "application/octet-stream"));
  const link = document.createElement("a");
  link.href = url;
  link.download = offeredName(name);
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), READ_MS);
}
