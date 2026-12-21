import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  getPricingCatalogStatus,
  getSessionCount,
  getTree,
  refreshPricingCatalog,
  reindex,
  reindexProviders,
} from "@/lib/tauri";
import { toastError } from "@/stores/toast";
import { createSyncManager } from "./SyncManager";

vi.mock("@/lib/tauri", () => ({
  getTree: vi.fn(async () => []),
  getSessionCount: vi.fn(async () => 1),
  getPricingCatalogStatus: vi.fn(),
  refreshPricingCatalog: vi.fn(async () => ({})),
  reindex: vi.fn(async () => 1),
  reindexProviders: vi.fn(async () => 1),
}));
vi.mock("@/i18n/index", () => ({ i18next: { t: (key: string) => key } }));
vi.mock("@/stores/toast", () => ({ toastError: vi.fn(), toastInfo: vi.fn() }));

const fresh = { updated_at: "2026-01-01T00:00:00Z", model_count: 1, needs_refresh: false };
const missing = { updated_at: null, model_count: 0, needs_refresh: true };

beforeEach(() => {
  vi.stubGlobal("window", new EventTarget());
  vi.mocked(getPricingCatalogStatus).mockResolvedValue(fresh);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

function manager(setIsLoading = vi.fn()) {
  return createSyncManager({
    setTree: vi.fn(),
    setSessionCount: vi.fn(),
    setIsLoading,
    syncTabsWithTree: vi.fn(),
  });
}

it.each([fresh, missing, { ...fresh, needs_refresh: true }])("runs one startup scan for catalog %o", async (status) => {
  vi.mocked(getPricingCatalogStatus).mockResolvedValue(status);
  const sync = manager();
  const first = sync.coldStart();
  const replay = sync.coldStart();
  await Promise.all([first, replay]);

  expect(getPricingCatalogStatus).toHaveBeenCalledTimes(1);
  expect(refreshPricingCatalog).toHaveBeenCalledTimes(status.needs_refresh ? 1 : 0);
  expect(reindex).toHaveBeenCalledTimes(status.needs_refresh ? 0 : 1);
  expect(getTree).toHaveBeenCalledTimes(2);
  expect(getSessionCount).toHaveBeenCalledTimes(2);
  expect(toastError).not.toHaveBeenCalled();
  expect(replay).toBe(first);
});

it("keeps an empty index loading through pricing and waits to refresh a provider", async () => {
  vi.mocked(getSessionCount).mockResolvedValueOnce(0);
  vi.mocked(getPricingCatalogStatus).mockResolvedValue(missing);
  const pricing = Promise.withResolvers<typeof fresh>();
  vi.mocked(refreshPricingCatalog).mockReturnValue(pricing.promise);
  const loading = vi.fn();
  const sync = manager(loading);
  const start = sync.coldStart();
  await vi.waitFor(() => expect(refreshPricingCatalog).toHaveBeenCalledOnce());
  const refresh = sync.syncProviders(["dsh"]);
  const finished = sync.refreshAfterMaintenance();
  expect(loading).not.toHaveBeenCalled();
  expect(reindexProviders).not.toHaveBeenCalled();
  expect(getTree).toHaveBeenCalledTimes(1);
  pricing.resolve(fresh);
  await Promise.all([start, finished, refresh]);
  expect(reindexProviders).toHaveBeenCalledWith(["dsh"], true);
  expect(getTree).toHaveBeenCalledTimes(3);
  expect(loading).toHaveBeenLastCalledWith(false);
  await sync.refreshAfterMaintenance();
  expect(getTree).toHaveBeenCalledTimes(4);
});

it("falls back to one index pass after shared retries and allows a later startup", async () => {
  vi.useFakeTimers();
  vi.mocked(getPricingCatalogStatus).mockResolvedValueOnce(missing);
  vi.mocked(refreshPricingCatalog).mockRejectedValue(new Error("offline"));
  const sync = manager();
  const starts = Promise.all([sync.coldStart(), sync.coldStart()]);
  await vi.runAllTimersAsync();
  await starts;
  expect(refreshPricingCatalog).toHaveBeenCalledTimes(3);
  expect(reindex).toHaveBeenCalledOnce();
  expect(toastError).toHaveBeenCalledOnce();
  await sync.coldStart();
  expect(reindex).toHaveBeenCalledTimes(2);
});
