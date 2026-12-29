const fields = new Set<() => boolean>();
const listeners = new Set<() => void>();

/** Somebody typed, or a field opened or closed. */
export function typed(): void {
  for (const listener of listeners) {
    listener();
  }
}

/** A place where something is being typed that is not kept yet. Returns what ends the watch. */
export function track(isTyped: () => boolean): () => void {
  fields.add(isTyped);
  typed();
  return () => {
    fields.delete(isTyped);
    typed();
  };
}

export function hasTyped(): boolean {
  return [...fields].some((isTyped) => isTyped());
}

export function onTyping(listener: () => void): () => void {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}
