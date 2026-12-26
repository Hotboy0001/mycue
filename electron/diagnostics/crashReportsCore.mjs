// Classify a helper exit for local crash logs without including content.

const CHILD_PROCESS = { GPU: 'gpu', Utility: 'utility' }
const CHILD_SERVICE = new Map([
  ['Natively Speech', 'speech'],
  ['Natively Auto Answer', 'auto_answer'],
  ['Network Service', 'network'],
  ['Storage Service', 'storage'],
  ['Audio Service', 'audio'],
  ['Video Capture', 'video_capture'],
])
const CHILD_REASONS = new Set(['crashed', 'oom', 'abnormal-exit', 'launch-failed', 'integrity-failure', 'killed', 'clean-exit', 'memory-eviction'])

/** The child_gone props for one child-process-gone `details`; null when there is nothing to say. */
export function childGoneProps(details, live) {
  if (!details || typeof details !== 'object') return null
  const proc = CHILD_PROCESS[details.type] || 'other'
  const props = {
    process: proc,
    reason: CHILD_REASONS.has(details.reason) ? details.reason : 'unknown',
    exit_code: Number.isFinite(details.exitCode) ? Math.trunc(details.exitCode) : 0,
    meeting: !!(live && live.meeting),
  }
  if (proc === 'utility') props.service = CHILD_SERVICE.get(String(details.name || '')) || 'other'
  return props
}
