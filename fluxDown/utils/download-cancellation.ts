const CONFIRM_TIMEOUT_MS = 1_000;
const POLL_INTERVAL_MS = 50;

/**
 * Request cancellation before releasing Chrome's filename pipeline and wait
 * for positive interruption evidence. A resolved cancel may be a no-op for
 * a completed item, and Firefox can take time to publish the interruption.
 */
export async function cancelBeforeFilenameResolution(
  downloadId: number,
  cancel: (downloadId: number) => Promise<void>,
  erase: (query: { id: number }) => Promise<unknown>,
  resolveFilename: (() => void) | undefined,
  stateOf: (downloadId: number) => Promise<string | undefined>,
): Promise<boolean> {
  let finished = false;
  let state: string | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<false>((resolve) => {
    timer = setTimeout(() => resolve(false), CONFIRM_TIMEOUT_MS);
  });

  const releaseFilename = () => {
    // Chrome drops the pipeline on interruption and rejects late suggestions.
    if (state !== "interrupted" && state !== "complete") {
      const suggest = resolveFilename;
      resolveFilename = undefined;
      suggest?.();
    }
  };

  const readState = async () => {
    try {
      state = await stateOf(downloadId);
    } catch {
      state = undefined;
    }
  };

  const confirm = async () => {
    const cancellation = (async () => {
      try {
        await cancel(downloadId);
        return true;
      } catch (error) {
        console.debug("[FluxDown] failed to cancel download:", downloadId, error);
        return false;
      }
    })();
    if (resolveFilename) {
      // Query immediately: the browser may wait for suggest before replying
      // to cancel. Release only an active or unreadable pipeline.
      await readState();
      if (finished) return false;
      releaseFilename();
      if (state === "complete") return false;
    }
    if (!(await cancellation) || finished) return false;
    while (!finished) {
      if (state !== "interrupted") await readState();
      if (state === "interrupted") return true;
      if (state === "complete") return false;
      if (!finished) await new Promise<void>((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
    }
    return false;
  };

  let confirmed: boolean;
  try {
    confirmed = await Promise.race([confirm(), deadline]);
  } finally {
    finished = true;
    clearTimeout(timer);
    releaseFilename();
  }
  if (confirmed) {
    Promise.resolve()
      .then(() => erase({ id: downloadId }))
      .catch((error: unknown) => {
        console.debug("[FluxDown] failed to erase cancelled download:", downloadId, error);
      });
  }
  return confirmed;
}
