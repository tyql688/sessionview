import { afterEach, expect, it, vi } from "vitest";
import { getPricingCatalogStatus, getSessionCount, getTree, refreshPricingCatalog, reindex } from "@/lib/tauri";
import { toastError } from "@/stores/toast";
import { createSyncManager } from "./SyncManager";

vi.mock("@/lib/tauri", () => ({
  getTree: vi.fn(async () => []),
  getSessionCount: vi.fn(async () => 1),
  getPricingCatalogStatus: vi.fn(),
  refreshPricingCatalog: vi.fn(async () => ({})),
  reindex: vi.fn(async () => 1),
}));
vi.mock("@/i18n/index", () => ({ i18next: { t: (key: string) => key } }));
vi.mock("@/stores/toast", () => ({ toastError: vi.fn(), toastInfo: vi.fn() }));

afterEach(() => {
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

it.each([true, false])("shares overlapping starts with a fresh price catalog: %s", async (fresh) => {
  vi.stubGlobal("window", new EventTarget());
  vi.mocked(getPricingCatalogStatus).mockResolvedValue({
    updated_at: fresh ? "2026-01-01T00:00:00Z" : null,
    model_count: fresh ? 1 : 0,
    needs_refresh: !fresh,
  });
  const sync = createSyncManager({
    setTree: vi.fn(),
    setSessionCount: vi.fn(),
    setIsLoading: vi.fn(),
    syncTabsWithTree: vi.fn(),
  });

  const first = sync.coldStart();
  const replay = sync.coldStart();
  await Promise.all([first, replay]);

  expect(getPricingCatalogStatus).toHaveBeenCalledTimes(1);
  expect(refreshPricingCatalog).toHaveBeenCalledTimes(fresh ? 0 : 1);
  expect(reindex).toHaveBeenCalledTimes(1);
  expect(getTree).toHaveBeenCalledTimes(2);
  expect(getSessionCount).toHaveBeenCalledTimes(2);
  expect(toastError).not.toHaveBeenCalled();
  expect(replay).toBe(first);
});
