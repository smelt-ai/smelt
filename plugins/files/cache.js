export const MAX_CACHE_BYTES = 32 * 1024 * 1024;

/**
 * @typedef {{ kind: "text", blob: Blob, version: string }
 *   | { kind: "image", blob: Blob, version: string | null }} CachedFileContent
 */

/** @param {CachedFileContent} value */
function byteLen(value) {
  return value.blob.size;
}

/** @param {string | null} machine @param {string} path */
function cacheKey(machine, path) {
  return `${machine ?? ""}\0${path}`;
}

export class FileContentCache {
  constructor(maxBytes = MAX_CACHE_BYTES) {
    this.maxBytes = maxBytes;
    this.totalBytes = 0;
    /** @type {Map<string, { machine: string | null, path: string, value: CachedFileContent, bytes: number }>} */
    this.entries = new Map();
  }

  /** @param {string | null} machine @param {string} path @returns {CachedFileContent | null} */
  get(machine, path) {
    const key = cacheKey(machine, path);
    const entry = this.entries.get(key);
    if (!entry) return null;
    this.entries.delete(key);
    this.entries.set(key, entry);
    return entry.value;
  }

  /** @param {string | null} machine @param {string} path @param {CachedFileContent} value */
  put(machine, path, value) {
    this.remove(machine, path);
    const bytes = byteLen(value);
    if (bytes > this.maxBytes / 2) return;
    this.entries.set(cacheKey(machine, path), { machine, path, value, bytes });
    this.totalBytes += bytes;
    for (const [key, entry] of this.entries) {
      if (this.totalBytes <= this.maxBytes) break;
      this.entries.delete(key);
      this.totalBytes -= entry.bytes;
    }
  }

  /** @param {string | null} machine @param {string} path */
  remove(machine, path) {
    const key = cacheKey(machine, path);
    const entry = this.entries.get(key);
    if (!entry) return;
    this.entries.delete(key);
    this.totalBytes -= entry.bytes;
  }

  /**
   * @param {string | null} machine
   * @param {string} prefix
   * @param {(path: string, base: string) => boolean} startsWith
   */
  removeUnder(machine, prefix, startsWith) {
    for (const [key, entry] of this.entries) {
      if (entry.machine === machine && startsWith(entry.path, prefix)) {
        this.entries.delete(key);
        this.totalBytes -= entry.bytes;
      }
    }
  }
}
