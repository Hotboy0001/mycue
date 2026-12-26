/**
 * The separate upstream licensing service is unavailable in this distribution.
 * Existing callers handle this error without contacting upstream.
 */
export const LicenseManager = {
  getInstance(): never {
    throw new Error('The upstream licensing service is unavailable in MyCue.');
  },
};

export function normalizePastedKey(_text: string): never {
  throw new Error('The upstream licensing service is unavailable in MyCue.');
}
