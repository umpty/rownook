/** JSON over several lines, or nothing when it is none. */
export function pretty(text: string): string | undefined {
  if (!/^\s*[[{]/.test(text)) {
    return undefined;
  }
  try {
    // Only white space changes: a number with many digits would lose some of them on the way through an object.
    JSON.parse(text);
  } catch {
    return undefined;
  }
  let depth = 0;
  return text.replace(/"(?:\\.|[^"\\])*"|[{}[\],:]|\s+/g, (part) => {
    if (part.startsWith('"') || part === ':') {
      return part === ':' ? ': ' : part;
    }
    if (/^\s/.test(part)) {
      return '';
    }
    const line = (): string => `\n${'  '.repeat(depth)}`;
    if (part === '{' || part === '[') {
      depth += 1;
      return `${part}${line()}`;
    }
    if (part === ',') {
      return `,${line()}`;
    }
    depth -= 1;
    return `${line()}${part}`;
  });
}
