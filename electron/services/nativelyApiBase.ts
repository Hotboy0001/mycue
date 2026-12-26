// Managed APIs are optional compatibility integrations. MyCue defaults to
// BYOK and local providers, and has no implicit remote managed service.
export const DEFAULT_NATIVELY_API_URL = 'mycue-disabled://managed-service';

export function managedApiConfigured(env: NodeJS.ProcessEnv = process.env): boolean {
  return /^https?:\/\//i.test(env.NATIVELY_API_URL || '');
}

export function nativelyApiBase(env: NodeJS.ProcessEnv = process.env): string {
  return (managedApiConfigured(env) ? env.NATIVELY_API_URL! : DEFAULT_NATIVELY_API_URL).replace(/\/+$/, '');
}

export function nativelySpeechUrl(env: NodeJS.ProcessEnv = process.env): string {
  const base = nativelyApiBase(env);
  return base.replace(/^https:/i, 'wss:').replace(/^http:/i, 'ws:') + '/v1/transcribe';
}
