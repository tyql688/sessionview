import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const listen = vi.hoisted(() => vi.fn());

vi.mock("@/lib/runtime", () => ({
  isTauriRuntime: true,
  backendToken: () => null,
  withBackendToken: (path: string) => path,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen,
}));

describe("backend event helpers", () => {
  beforeEach(() => {
    vi.resetModules();
    listen.mockReset();
  });

  it("passes backend event payloads to the handler", async () => {
    const handler = vi.fn();
    let eventHandler: ((event: { payload: { phase: string } }) => void) | undefined;
    listen.mockImplementation(async (_name, callback) => {
      eventHandler = callback;
      return () => {};
    });

    const { listenBackendEvent } = await import("@/lib/backend-events");
    await listenBackendEvent("maintenance-status", handler);
    eventHandler?.({ payload: { phase: "started" } });

    expect(handler).toHaveBeenCalledWith({ phase: "started" });
  });

  it("absorbs async unlisten failures", async () => {
    const unlistenError = new TypeError("Cannot read properties of undefined");
    const rawUnlisten = vi.fn(() => Promise.reject(unlistenError));
    listen.mockResolvedValue(rawUnlisten);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);

    try {
      const { listenBackendEvent } = await import("@/lib/backend-events");
      const unlisten = await listenBackendEvent("maintenance-status", vi.fn());

      unlisten();
      await Promise.resolve();

      expect(rawUnlisten).toHaveBeenCalledTimes(1);
      expect(warn).toHaveBeenCalledWith("Failed to unlisten backend event maintenance-status:", unlistenError);
    } finally {
      warn.mockRestore();
    }
  });

  it("only calls the underlying unlisten once", async () => {
    const rawUnlisten = vi.fn();
    listen.mockResolvedValue(rawUnlisten);

    const { listenBackendEvent } = await import("@/lib/backend-events");
    const unlisten = await listenBackendEvent("maintenance-status", vi.fn());

    unlisten();
    unlisten();

    expect(rawUnlisten).toHaveBeenCalledTimes(1);
  });

  it("silences Tauri event plugin unregister compatibility noise", async () => {
    const unlistenError = new TypeError("Cannot read properties of undefined (reading 'unregisterListener')");
    const rawUnlisten = vi.fn(() => Promise.reject(unlistenError));
    listen.mockResolvedValue(rawUnlisten);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);

    try {
      const { listenBackendEvent } = await import("@/lib/backend-events");
      const unlisten = await listenBackendEvent("maintenance-status", vi.fn());

      unlisten();
      await Promise.resolve();

      expect(rawUnlisten).toHaveBeenCalledTimes(1);
      expect(warn).not.toHaveBeenCalled();
    } finally {
      warn.mockRestore();
    }
  });
});

describe("headless event stream", () => {
  const sources: MockSource[] = [];
  class MockSource extends EventTarget {
    static CLOSED = 2;
    readyState = 0;
    onerror?: () => void;
    close = vi.fn(() => {
      this.readyState = MockSource.CLOSED;
    });
    constructor() {
      super();
      sources.push(this);
    }
    emitStatus() {
      this.dispatchEvent(new MessageEvent("maintenance-status", { data: '{"phase":"finished"}' }));
    }
  }

  beforeEach(() => {
    vi.resetModules();
    vi.doMock("@/lib/runtime", () => ({ isTauriRuntime: false, withBackendToken: (path: string) => path }));
    vi.useFakeTimers();
    vi.stubGlobal("window", Object.assign(new EventTarget(), { setTimeout, clearTimeout }));
    vi.stubGlobal("EventSource", MockSource);
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });

  afterEach(() => {
    sources.length = 0;
    vi.restoreAllMocks();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.doUnmock("@/lib/runtime");
  });

  it.each(["reload", "closed", "retry"])("reports only live connection failures during %s", async (scenario) => {
    const { listenBackendEvent } = await import("@/lib/backend-events");
    const unlisten = await listenBackendEvent("maintenance-status", vi.fn());
    const source = sources[0];
    if (scenario !== "retry") source.readyState = MockSource.CLOSED;
    source.onerror?.();
    if (scenario === "reload") window.dispatchEvent(new Event("pagehide"));
    vi.runAllTimers();
    expect(console.warn).toHaveBeenCalledTimes(scenario === "reload" ? 0 : 1);
    expect(source.close).toHaveBeenCalledTimes(scenario === "reload" ? 1 : 0);
    unlisten();
  });

  it("keeps subscribers on native retry and restores them after a terminal disconnect", async () => {
    const { listenBackendEvent } = await import("@/lib/backend-events");
    const first = vi.fn();
    const second = vi.fn();
    const offFirst = await listenBackendEvent("maintenance-status", first);
    sources[0].onerror?.();
    const offTemporary = await listenBackendEvent("maintenance-status", vi.fn());
    expect(sources).toHaveLength(1);
    offTemporary();
    sources[0].readyState = MockSource.CLOSED;
    sources[0].onerror?.();
    vi.runAllTimers();
    const offSecond = await listenBackendEvent("maintenance-status", second);
    expect(sources).toHaveLength(2);
    sources[1].emitStatus();
    expect(first).toHaveBeenCalledOnce();
    expect(second).toHaveBeenCalledOnce();
    offFirst();
    offFirst();
    sources[1].emitStatus();
    expect(first).toHaveBeenCalledOnce();
    expect(second).toHaveBeenCalledTimes(2);
    expect(sources[1].close).not.toHaveBeenCalled();
    offSecond();
    expect(sources[1].close).toHaveBeenCalledOnce();
  });

  it("restores a cached page once and leaves a disposed page disconnected", async () => {
    const { listenBackendEvent } = await import("@/lib/backend-events");
    const handler = vi.fn();
    const unlisten = await listenBackendEvent("maintenance-status", handler);
    const hide = () => window.dispatchEvent(Object.assign(new Event("pagehide"), { persisted: true }));
    const restore = () => window.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }));
    hide();
    restore();
    expect(sources).toHaveLength(1);
    expect(sources[0].close).not.toHaveBeenCalled();
    sources[0].readyState = MockSource.CLOSED;
    sources[0].onerror?.();
    hide();
    vi.runAllTimers();
    restore();
    restore();
    expect(sources).toHaveLength(2);
    sources[1].emitStatus();
    expect(handler).toHaveBeenCalledOnce();
    expect(console.warn).not.toHaveBeenCalled();
    unlisten();
    restore();
    expect(sources).toHaveLength(2);
  });
});
