import { beforeEach, describe, expect, it, vi } from "vitest";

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
      expect(warn).toHaveBeenCalledWith(
        "Failed to unlisten backend event maintenance-status:",
        unlistenError,
      );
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
  it.each(["reload", "closed", "retry"])("reports only live connection failures during %s", async (scenario) => {
    vi.resetModules();
    vi.doMock("@/lib/runtime", () => ({ isTauriRuntime: false, withBackendToken: (path: string) => path }));
    vi.useFakeTimers();
    vi.stubGlobal("window", Object.assign(new EventTarget(), { setTimeout, clearTimeout }));
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const close = vi.fn();
    let source: MockSource;
    class MockSource extends EventTarget {
      static CLOSED = 2;
      readyState = scenario === "retry" ? 0 : MockSource.CLOSED;
      close = close;
      onerror?: () => void;
      constructor() {
        super();
        source = this;
      }
    }
    vi.stubGlobal("EventSource", MockSource);
    try {
      const { listenBackendEvent } = await import("@/lib/backend-events");
      const unlisten = await listenBackendEvent("maintenance-status", vi.fn());
      source!.onerror?.();
      if (scenario === "reload") window.dispatchEvent(new Event("pagehide"));
      vi.runAllTimers();
      expect(warn).toHaveBeenCalledTimes(scenario === "reload" ? 0 : 1);
      expect(close).toHaveBeenCalledTimes(scenario === "reload" ? 1 : 0);
      unlisten();
    } finally {
      warn.mockRestore();
      vi.useRealTimers();
      vi.unstubAllGlobals();
      vi.doUnmock("@/lib/runtime");
    }
  });
});
