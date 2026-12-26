import { CredentialsManager } from './CredentialsManager';
import type { SearchProvider } from '../premium/contracts';
import { TavilySearchProvider } from './webSearch/TavilySearchProvider';

/** Resolve the user's own search provider at the time of each request. */
export function resolveCompanySearchProvider(): SearchProvider | null {
  const key = CredentialsManager.getInstance().getTavilyApiKey();
  return key ? new TavilySearchProvider(key) : null;
}
