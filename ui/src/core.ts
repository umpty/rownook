import { invoke } from '@tauri-apps/api/core';
import { z } from './shape.ts';

/** What went wrong, in the words of the core. */
export class Trouble extends Error {
  readonly kind: string;
  readonly fingerprint: string | undefined;

  constructor(text: string, kind: string, fingerprint?: string, options?: ErrorOptions) {
    super(text, options);
    this.name = 'Trouble';
    this.kind = kind;
    this.fingerprint = fingerprint;
  }
}

const problem = z.object({
  text: z.string(),
  problem: z.object({ kind: z.string(), fingerprint: z.string().optional() }),
});

/** The one way to the core. The answer is checked before anything uses it. */
export async function call<T>(name: string, input: object, shape: z.ZodType<T>): Promise<T> {
  let answer: unknown;
  try {
    answer = await invoke('call', { name, input });
  } catch (error) {
    const { data } = problem.safeParse(error);
    throw data === undefined
      ? new Error(String(error), { cause: error })
      : new Trouble(data.text, data.problem.kind, data.problem.fingerprint, { cause: error });
  }
  return shape.parse(answer);
}

export const nothing = z.null().transform(() => undefined);

/** What to tell somebody about an error. */
export function words(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
