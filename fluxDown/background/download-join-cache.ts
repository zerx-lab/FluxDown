export function setRecent<K, V>(map: Map<K, V>, limit: number, key: K, value: V): [K, V] | undefined {
  map.delete(key);
  let evicted: [K, V] | undefined;
  if (map.size === limit) {
    evicted = map.entries().next().value;
    if (evicted) map.delete(evicted[0]);
  }
  map.set(key, value);
  return evicted;
}

const EVICTION_BUCKET_BITS = 13;
const EVICTION_BUCKETS = 1 << EVICTION_BUCKET_BITS;

function evictionHash(key: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < key.length; i++) hash = Math.imul(hash ^ key.charCodeAt(i), 0x01000193);
  return hash;
}

/** Two expiry buckets per key. Collisions can withhold evidence, never resurrect an evicted join. */
export class LiveEvictions {
  private expirations?: Float64Array;

  remember(key: string, until: number): void {
    const expirations = this.expirations ??= new Float64Array(2 * EVICTION_BUCKETS);
    const hash = evictionHash(key);
    const lo = hash & (EVICTION_BUCKETS - 1);
    const hi = EVICTION_BUCKETS + (hash >>> (32 - EVICTION_BUCKET_BITS));
    expirations[lo] = Math.max(expirations[lo], until);
    expirations[hi] = Math.max(expirations[hi], until);
  }

  has(key: string, now: number): boolean {
    const expirations = this.expirations;
    if (!expirations) return false;
    const hash = evictionHash(key);
    return now < expirations[hash & (EVICTION_BUCKETS - 1)] &&
      now < expirations[EVICTION_BUCKETS + (hash >>> (32 - EVICTION_BUCKET_BITS))];
  }

  clear(): void {
    this.expirations = undefined;
  }
}
