// The shared observer returns extensible JSON. Validate only the displayed
// fields; absent, unlimited and malformed values must never become zero.
export const RESOURCE_POLL_MS = 15_000;
export const RESOURCE_STALE_MS = 45_000;

type RecordValue = Record<string, unknown>;
const record = (v: unknown): RecordValue =>
  v !== null && typeof v === 'object' ? (v as RecordValue) : {};
const number = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null;
const known = (v: unknown) => {
  const f = record(v);
  return f.status === 'known' ? number(f.value) : null;
};
const percent = (v: unknown) => {
  const n = number(v);
  return n !== null && n <= 100 ? n : null;
};
export function resourceTone(value: number | null) {
  return value === null
    ? 'text-low'
    : value >= 80
      ? 'text-error'
      : value >= 70
        ? 'text-orange-500'
        : 'text-success';
}
// Host history has an explicit observation time and a separate past flag.
// Only live panels should discard older measurements on a wall-clock timer.
export function resourceView(
  data: unknown,
  unavailable: boolean,
  now: number | 'snapshot'
) {
  const root = record(data);
  const timestamp =
    typeof root.timestamp === 'string' ? Date.parse(root.timestamp) : NaN;
  const stale =
    unavailable ||
    !Number.isFinite(timestamp) ||
    (now !== 'snapshot' &&
      (now - timestamp >= RESOURCE_STALE_MS || timestamp > now + 5000));
  const system = record(root.system_visible);
  const total = known(system.memory_total_bytes);
  const available = known(system.memory_available_bytes);
  const ram =
    total !== null && total > 0 && available !== null && available <= total
      ? ((total - available) / total) * 100
      : null;
  const swapTotal = known(system.swap_total_bytes);
  const swapUsed = known(system.swap_used_bytes);
  const validSwap =
    !stale && swapTotal !== null && swapUsed !== null && swapUsed <= swapTotal;
  const disks = Array.isArray(root.disks) ? root.disks : [];
  const matches = disks.filter((d) => record(d).target === 'worktree_base');
  const observation = record(
    record(matches.length === 1 ? matches[0] : null).observation
  );
  const disk = record(
    observation.status === 'known' ? observation.value : null
  );
  const diskTotal = number(disk.total_bytes);
  const diskUsed = number(disk.used_bytes);
  const diskPercent = percent(disk.used_percent);
  const validDisk =
    !stale &&
    diskTotal !== null &&
    diskTotal > 0 &&
    diskUsed !== null &&
    diskUsed <= diskTotal &&
    diskPercent !== null &&
    Math.abs(diskPercent - (diskUsed / diskTotal) * 100) < 0.000001;
  const availableBytes = number(disk.available_bytes);
  const cgroup = record(root.cgroup);
  const limit = (field: unknown) =>
    stale
      ? null
      : record(field).status === 'unlimited'
        ? ('unlimited' as const)
        : known(field);
  return {
    stale,
    cpuCount: stale ? null : known(system.online_cpu_count),
    cpuLimit: limit(cgroup.cpu_quota_cores),
    memoryLimit: limit(cgroup.memory_max_bytes),
    availableBytes:
      validDisk &&
      availableBytes !== null &&
      availableBytes <= diskTotal - diskUsed
        ? availableBytes
        : null,
    timestamp: Number.isFinite(timestamp)
      ? new Date(timestamp).toISOString()
      : 'unknown',
    cpu: stale ? null : percent(known(record(system.cpu_usage).percent)),
    duration: number(record(system.cpu_usage).sampling_duration_ms),
    ram: stale ? null : ram,
    memory: {
      used:
        stale || ram === null || total === null || available === null
          ? null
          : total - available,
      total: stale ? null : total,
    },
    swap: {
      used: validSwap ? swapUsed : null,
      total: validSwap ? swapTotal : null,
      percent: validSwap
        ? swapTotal === 0
          ? 0
          : (swapUsed / swapTotal) * 100
        : null,
    },
    diskStatus: unavailable
      ? 'unavailable'
      : stale
        ? 'stale'
        : validDisk
          ? 'known'
          : observation.error === 'unreadable_destination'
            ? 'unreadableDestination'
            : 'unknown',
    disk: {
      percent: validDisk ? diskPercent : null,
      used: validDisk ? diskUsed : null,
      total: validDisk ? diskTotal : null,
    },
  };
}

// Presentation only: preserve raw bytes and percentage/threshold calculations.
export function formatDiskCapacity(value: number | null, locale?: string) {
  if (value === null) return '—';
  const rounded = Math.round(value / 1e9);
  return `${locale ? new Intl.NumberFormat(locale).format(rounded) : rounded}GB`;
}
