import { lazy, type ComponentType, type LazyExoticComponent } from "react";

const RELOAD_FLAG_PREFIX = "lazy-reload:";

/**
 * A chunk that couldn't be loaded, even after a reload. React keeps the
 * failure for the life of the page, so only another reload can recover:
 * `PageErrorFallback` offers that in place of "Try again".
 */
export class ChunkLoadError extends Error {
  constructor(name: string, cause: unknown) {
    super(
      `Failed to load "${name}": ${cause instanceof Error ? cause.message : String(cause)}`,
      { cause },
    );
    this.name = "ChunkLoadError";
  }
}

export type LazyChunk<T extends ComponentType<unknown>> =
  LazyExoticComponent<T> & {
    /** Starts the download ahead of rendering. A failure is left for the
     * render to meet: it tries again, and reloads if that fails too. */
    preload: () => void;
    /** Whether the code has arrived, so rendering it won't suspend for long. */
    isLoaded: () => boolean;
  };

/**
 * Wraps React.lazy so that a failed dynamic import (typically a stale chunk
 * 404 after a deploy) triggers a one-time full reload to fetch the current
 * deploy, rather than rendering a dead error screen. A sessionStorage flag
 * keyed by chunk name guards against reload loops if the chunk genuinely
 * cannot be loaded.
 */
export function lazyWithReload<T extends ComponentType<unknown>>(
  name: string,
  factory: () => Promise<{ default: T }>,
): LazyChunk<T> {
  const flagKey = `${RELOAD_FLAG_PREFIX}${name}`;
  let loading: Promise<{ default: T }> | null = null;
  let loaded = false;

  function load(): Promise<{ default: T }> {
    loading ??= factory().then(
      (mod) => {
        loaded = true;
        return mod;
      },
      (error: unknown) => {
        loading = null;
        throw error;
      },
    );
    return loading;
  }

  const component = lazy(async () => {
    try {
      const mod = await load();
      // Loaded successfully; clear any prior reload marker.
      sessionStorage.removeItem(flagKey);
      return mod;
    } catch (error) {
      const alreadyReloaded = sessionStorage.getItem(flagKey) != null;
      if (!alreadyReloaded) {
        sessionStorage.setItem(flagKey, "1");
        console.warn(`Failed to load chunk "${name}", reloading`, error);
        window.location.reload();
        // Return a never-resolving promise so we stay suspended until reload.
        return new Promise<{ default: T }>(() => {});
      }
      // Already reloaded once and still failing — surface the error.
      throw new ChunkLoadError(name, error);
    }
  });

  return Object.assign(component, {
    preload: () => void load().catch(() => {}),
    isLoaded: () => loaded,
  });
}
