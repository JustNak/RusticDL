/**
 * Zero-dependency content script that observes `<a download="name" href="...">`
 * clicks (including programmatic `a.click()`) and forwards the same-origin
 * filename hint to the background script.
 *
 * Why: Firefox blocking webRequest never sees the HTML `download` attribute,
 * and Chromium under CDP/automated download managers can replace the disk path
 * with a UUID before `onDeterminingFilename`. Forwarding only the filename hint
 * lets RusticDL preserve the author's intended name on both browsers.
 */
(() => {
  type RuntimeLike = {
    sendMessage?: (message: unknown) => Promise<unknown> | void;
  };
  const globalApi = globalThis as {
    browser?: { runtime?: RuntimeLike };
    chrome?: { runtime?: RuntimeLike };
  };

  function sendHint(url: string, filename: string): void {
    const runtime = globalApi.browser?.runtime ?? globalApi.chrome?.runtime;
    if (!runtime?.sendMessage) return;
    try {
      const result = runtime.sendMessage({
        type: 'download_attr_hint',
        url,
        filename,
      });
      if (result && typeof (result as Promise<unknown>).catch === 'function') {
        (result as Promise<unknown>).catch(() => {
          // Background worker unavailable or extension reloaded.
        });
      }
    } catch {
      // Extension context invalidated after reload.
    }
  }

  document.addEventListener(
    'click',
    (event) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      const anchor = target.closest('a[download][href]');
      if (!(anchor instanceof HTMLAnchorElement)) return;
      const filename = anchor.getAttribute('download')?.trim();
      if (!filename) return;
      const href = anchor.href;
      if (!href || (!href.startsWith('http://') && !href.startsWith('https://'))) return;
      try {
        // HTML spec: `<a download>` only applies to same-origin URLs.
        if (new URL(href).origin !== location.origin) return;
      } catch {
        return;
      }
      sendHint(href, filename);
    },
    true,
  );
})();
