const DIVISIONS = [
  { amount: 60, unit: "second" },
  { amount: 60, unit: "minute" },
  { amount: 24, unit: "hour" },
  { amount: 7, unit: "day" },
  { amount: 4.34524, unit: "week" },
  { amount: 12, unit: "month" },
  { amount: Number.POSITIVE_INFINITY, unit: "year" },
] as const;

export function formatRelativeTime(date: Date | string, locale: string) {
  const target = typeof date === "string" ? new Date(date) : date;
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: "auto" });

  let duration = (target.getTime() - Date.now()) / 1000;

  for (const division of DIVISIONS) {
    if (Math.abs(duration) < division.amount) {
      return rtf.format(Math.round(duration), division.unit);
    }
    duration /= division.amount;
  }
  return rtf.format(0, "second");
}

const LONG_UNITS = [
  { unit: "day", seconds: 86_400 },
  { unit: "hour", seconds: 3_600 },
  { unit: "minute", seconds: 60 },
] as const;

/** A duration in its largest unit, "2 days". Under a minute, it counts for one. */
export function formatDuration(seconds: number, locale: string) {
  const { unit, seconds: size } = LONG_UNITS.find((known) => seconds >= known.seconds) ?? LONG_UNITS[2];
  const amount = Math.max(1, Math.floor(seconds / size));
  return new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "long" }).format(amount);
}

/** In powers of 1024, as the limits of the server. French writes an octet where English writes a byte. */
export function formatBytes(bytes: number, locale: string) {
  const byte = locale.startsWith("fr") ? "o" : "B";
  const units = [byte, `Ki${byte}`, `Mi${byte}`, `Gi${byte}`];
  const power = bytes < 1 ? 0 : Math.min(units.length - 1, Math.floor(Math.log2(bytes) / 10));
  const amount = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 }).format(bytes / 1024 ** power);
  return `${amount}\u00a0${units[power]}`;
}
