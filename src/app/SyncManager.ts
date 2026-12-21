import type { TreeNode } from "@/lib/types";
import {
  reindex,
  getTree,
  getSessionCount,
  reindexProviders,
  getPricingCatalogStatus,
  refreshPricingCatalog,
} from "@/lib/tauri";
import { i18next } from "@/i18n/index";
import { toastError, toastInfo } from "@/stores/toast";

export interface SyncCallbacks {
  setTree: (tree: TreeNode[]) => void;
  setSessionCount: (count: number) => void;
  setIsLoading: (loading: boolean) => void;
  syncTabsWithTree: (treeData: TreeNode[]) => void;
}

export function createSyncManager(callbacks: SyncCallbacks) {
  let startup: Promise<void> | undefined;
  let syncInFlight = false;
  let pendingFullSync = false;

  function maintenanceErrorMessage(error: unknown): string {
    const message = String(error);
    return message.includes("maintenance task already running") ? i18next.t("toast.maintenanceBusy") : message;
  }

  async function refreshTree() {
    const [treeData, count] = await Promise.all([getTree(), getSessionCount()]);
    callbacks.setTree(treeData);
    callbacks.setSessionCount(count);
    // Sync open tab titles with latest tree data
    callbacks.syncTabsWithTree(treeData);
    window.dispatchEvent(new CustomEvent("usage-data-changed"));
    return count > 0;
  }

  async function syncFromDisk(options?: { showSpinner?: boolean }) {
    const showSpinner = options?.showSpinner ?? false;

    if (syncInFlight) {
      pendingFullSync = true;
      return;
    }

    syncInFlight = true;
    if (showSpinner) {
      callbacks.setIsLoading(true);
    }

    try {
      await reindex();
      await refreshTree();
    } catch (e) {
      toastError(maintenanceErrorMessage(e));
    } finally {
      syncInFlight = false;
      if (showSpinner) {
        callbacks.setIsLoading(false);
      }
      if (pendingFullSync) {
        pendingFullSync = false;
        void syncFromDisk({ showSpinner });
      }
    }
  }

  async function syncProviders(providers: string[], showSpinner = true) {
    if (providers.length === 0) return;
    if (startup) await startup;

    if (syncInFlight) {
      pendingFullSync = true;
      return;
    }

    syncInFlight = true;
    if (showSpinner) callbacks.setIsLoading(true);

    try {
      await reindexProviders(providers, true);
      await refreshTree();
    } catch (e) {
      toastError(maintenanceErrorMessage(e));
    } finally {
      syncInFlight = false;
      if (showSpinner) callbacks.setIsLoading(false);
      if (pendingFullSync) {
        pendingFullSync = false;
        void syncFromDisk({ showSpinner });
      }
    }
  }

  /**
   * First use: fetch prices and reprice the cached index in one backend job.
   * A failed fetch leaves existing usage intact and retries next launch.
   */
  async function bootstrapPricingIfNeeded(): Promise<boolean> {
    const t = (key: string): string => i18next.t(key);
    const pricing = await getPricingCatalogStatus().catch((error: unknown) => {
      toastError(String(error));
      return null;
    });
    if (!pricing || (pricing.updated_at && !pricing.needs_refresh)) return false;

    if (!pricing.updated_at) toastInfo(t("usage.firstUseBootstrap"));
    // The catalog fetch is a single short HTTP request but flaky networks are
    // common; retry with linear backoff before deferring to the next launch.
    const PRICING_FETCH_ATTEMPTS = 3;
    const RETRY_BACKOFF_MS = 2000;
    for (let attempt = 1; ; attempt++) {
      try {
        await refreshPricingCatalog();
        return true;
      } catch (error) {
        if (attempt === PRICING_FETCH_ATTEMPTS) {
          toastError(`${t("usage.firstUseBootstrapFailed")}: ${String(error)}`);
          return false;
        }
        await new Promise((resolve) => setTimeout(resolve, RETRY_BACKOFF_MS * attempt));
      }
    }
  }

  /** Load cached tree immediately, then reindex in background. */
  async function runColdStart() {
    // Show cached data instantly so the user doesn't stare at a spinner
    let cacheHit = false;
    try {
      cacheHit = await refreshTree();
    } catch (error) {
      console.warn("Cold start tree refresh failed before reindex:", error);
    }
    // Only dismiss spinner early on cache hit; keep it up on cache miss
    if (cacheHit) callbacks.setIsLoading(false);

    try {
      // A successful catalog refresh already commits a full index pass.
      const indexed = await bootstrapPricingIfNeeded();
      if (!indexed) await reindex();
      await refreshTree();
    } catch (e) {
      toastError(maintenanceErrorMessage(e));
    } finally {
      if (!cacheHit) callbacks.setIsLoading(false);
    }
  }

  return {
    syncFromDisk,
    syncProviders,
    refreshTree,
    // The startup command and its maintenance event can complete together.
    refreshAfterMaintenance: () => startup ?? refreshTree(),
    coldStart() {
      // StrictMode can replay the mount effect while the initial scan is running.
      startup ??= runColdStart().finally(() => {
        startup = undefined;
      });
      return startup;
    },
  };
}
