export function emojiWithTone(skins: readonly { native: string }[], tone: number): string {
  if (tone === 0) return skins[0]?.native ?? '';
  const modifier = String.fromCodePoint(0x1f3fa + tone);
  // Multi-person emoji have mixed-tone variants, not just a six-entry array.
  // A single selected tone must match every modifier in that sequence.
  const match = skins.find(({ native }) => {
    const modifiers = Array.from(native).filter((character) => character >= '\u{1f3fb}' && character <= '\u{1f3ff}');
    return modifiers.length > 0 && modifiers.every((character) => character === modifier);
  });
  return (match ?? skins[0])?.native ?? '';
}
