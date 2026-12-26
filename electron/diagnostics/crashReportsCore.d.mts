export function childGoneProps(
  details: { type?: string; reason?: string; exitCode?: number; name?: string } | null | undefined,
  live?: { meeting: boolean } | null,
): { process: 'gpu' | 'utility' | 'other'; reason: string; exit_code: number; meeting: boolean; service?: string } | null;
