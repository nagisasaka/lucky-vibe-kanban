const pattern =
  /^(async|input|approval):([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}):([A-Za-z0-9._:-]{1,128})$/;

export function readPushTarget(value: string | null) {
  const parts = value?.match(pattern);
  if (!parts || parts[0] !== value) return null;
  return {
    kind: parts[1] as 'async' | 'input' | 'approval',
    attemptId: parts[2],
    referenceId: parts[3],
  };
}
