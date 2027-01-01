// src/test/secrets.ts

/** Every text reachable from `value`, an error's cause included: where a secret would be found again. */
export function textOf(value: unknown, seen = new Set<unknown>()): string {
  if (typeof value === "string") return value;
  if (typeof value !== "object" || value === null || seen.has(value)) return "";
  seen.add(value);
  const own = value instanceof Error ? [value.message, value.stack, value.cause] : [];
  return [...own, ...Object.entries(value).flat()].map((part) => textOf(part, seen)).join("\n");
}
