// src/lib/invisible-characters.ts

/** A piece of text as it is, or one character nobody would see, with its name. */
export type TextPart = Readonly<{ text: string; code: string | null }>;

/**
 * What shows nothing, or only changes how its neighbours show: controls,
 * direction marks, zero-width characters, variation selectors, the blank
 * Hangul and Braille ones, and every space but the ordinary one.
 */
const INVISIBLE =
  /[\p{Cc}\p{Cf}\p{Cs}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\u{2800}]|(?! )\p{Zs}/u;

/** Cuts `text` around each invisible character. The parts joined give `text` back. */
export function splitInvisible(text: string): TextPart[] {
  const parts: TextPart[] = [];
  let plain = "";
  const flush = () => {
    if (plain) parts.push({ text: plain, code: null });
    plain = "";
  };
  for (const char of text) {
    if (INVISIBLE.test(char)) {
      flush();
      const code = char.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0");
      parts.push({ text: char, code: `U+${code}` });
    } else {
      plain += char;
    }
  }
  flush();
  return parts;
}
