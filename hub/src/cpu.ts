/** One byte per minute, oldest first. Zero means missing, one means idle. */
const DAY = 24 * 60;
const minute = (now: number) => Math.floor(now / 60_000);

export interface History {
  last: number;
  samples: Uint8Array;
}

export function record(history: History | undefined, value: number, now: number): History {
  const last = minute(now);
  const samples = history?.samples ?? new Uint8Array(DAY);
  if (history) {
    const skip = Math.min(DAY, last - history.last);
    if (skip > 0) {
      samples.copyWithin(0, skip);
      samples.fill(0, DAY - skip);
    }
  }
  samples[DAY - 1] = Math.max(0, Math.min(254, Math.round(value))) + 1;
  return { last, samples };
}

/** Align every machine to the same window, even when it stopped reporting. */
export function usage(history: History | undefined, now: number, minutes: 15 | 60 = 15) {
  const offset = history ? minute(now) - history.last : DAY;
  let sum = 0;
  let count = 0;
  let peak: number | undefined;
  const bars = [];
  for (let start = 0; start < DAY; start += minutes) {
    let total = 0;
    let n = 0;
    for (let i = start; i < start + minutes; i++) {
      const sample = history?.samples[i + offset];
      if (!sample) continue;
      total += sample - 1;
      n++;
    }
    sum += total;
    count += n;
    const mean = n ? Math.round(total / n) : undefined;
    if (mean !== undefined && (peak === undefined || mean > peak)) peak = mean;
    bars.push({ start, n, mean });
  }
  return {
    bars,
    mean: count ? Math.round(sum / count) : undefined,
    peak,
    coverage: Math.floor(100 * count / DAY),
    first: (minute(now) - DAY + 1) * 60_000,
  };
}

/** Job-count history (running + queued) with tenth-job means and integer peaks. */
export function jobUsage(history: History | undefined, now: number, minutes: 15 | 60 = 15) {
  const offset = history ? minute(now) - history.last : DAY;
  let sum = 0;
  let count = 0;
  let peak: number | undefined;
  const bars = [];
  for (let start = 0; start < DAY; start += minutes) {
    let total = 0;
    let n = 0;
    let max: number | undefined;
    for (let i = start; i < start + minutes; i++) {
      const sample = history?.samples[i + offset];
      if (!sample) continue;
      const value = sample - 1;
      total += value;
      n++;
      if (max === undefined || value > max) max = value;
    }
    sum += total;
    count += n;
    if (max !== undefined && (peak === undefined || max > peak)) peak = max;
    const mean = n ? Math.round((total / n) * 10) / 10 : undefined;
    bars.push({ start, n, mean, max });
  }
  return {
    bars,
    mean: count ? Math.round((sum / count) * 10) / 10 : undefined,
    peak,
    coverage: Math.floor((100 * count) / DAY),
    first: (minute(now) - DAY + 1) * 60_000,
  };
}
