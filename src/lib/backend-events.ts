import { listen, type UnlistenFn as TauriUnlistenFn } from "@tauri-apps/api/event";
import { isTauriRuntime, withBackendToken } from "@/lib/runtime";
import type { MaintenanceEvent } from "@/lib/types";

type RuntimeUnlistenFn = () => void | Promise<void>;

export interface BackendEventPayloads {
  "maintenance-status": MaintenanceEvent;
}

export function listenBackendEvent<Name extends keyof BackendEventPayloads>(
  name: Name,
  handler: (payload: BackendEventPayloads[Name]) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime) {
    return Promise.resolve(listenViaSse(name, handler));
  }
  return listen<BackendEventPayloads[Name]>(name, (event) => {
    handler(event.payload);
  }).then((unlisten) => safeUnlisten(name, unlisten));
}

export type UnlistenFn = () => void;

// Keep subscriptions independent of the transport. A terminal error closes
// the EventSource permanently, while a retryable one reconnects in place.
const subscriptions = new Set<{
  name: keyof BackendEventPayloads;
  onMessage: (event: MessageEvent<string>) => void;
}>();
let sseSource: EventSource | null = null;
let closedWarning: number | undefined;

function connect(): EventSource {
  if (sseSource && sseSource.readyState !== EventSource.CLOSED) return sseSource;
  const source = new EventSource(withBackendToken("/api/events"));
  source.onerror = () => {
    if (source !== sseSource) return;
    if (source.readyState === EventSource.CLOSED) {
      // Chromium can report a closed stream just before pagehide on reload.
      window.clearTimeout(closedWarning);
      closedWarning = window.setTimeout(() => console.warn("backend event stream closed"), 0);
      return;
    }
    console.warn("backend event stream error (browser will retry)");
  };
  for (const { name, onMessage } of subscriptions) source.addEventListener(name, onMessage);
  sseSource = source;
  return source;
}

function disconnect() {
  sseSource?.close();
  sseSource = null;
}

function onPageHide(event: PageTransitionEvent) {
  window.clearTimeout(closedWarning);
  // A cached page can still receive the end of an in-flight maintenance task.
  if (!event.persisted) disconnect();
}

function onPageShow(event: PageTransitionEvent) {
  if (event.persisted) connect();
}

function listenViaSse<Name extends keyof BackendEventPayloads>(
  name: Name,
  handler: (payload: BackendEventPayloads[Name]) => void,
): UnlistenFn {
  const onMessage = (event: MessageEvent<string>) => {
    let payload: BackendEventPayloads[Name];
    try {
      payload = JSON.parse(event.data) as BackendEventPayloads[Name];
    } catch (error) {
      console.error(`Failed to parse backend event ${name}:`, error);
      return;
    }
    handler(payload);
  };
  const source = connect();
  if (subscriptions.size === 0) {
    window.addEventListener("pagehide", onPageHide);
    window.addEventListener("pageshow", onPageShow);
  }
  const subscription = { name, onMessage };
  subscriptions.add(subscription);
  source.addEventListener(name, onMessage);
  return () => {
    if (!subscriptions.delete(subscription)) return;
    sseSource?.removeEventListener(name, onMessage);
    if (subscriptions.size === 0) {
      window.removeEventListener("pagehide", onPageHide);
      window.removeEventListener("pageshow", onPageShow);
      window.clearTimeout(closedWarning);
      disconnect();
    }
  };
}

function safeUnlisten(eventName: string, unlisten: TauriUnlistenFn): UnlistenFn {
  // Tauri's d.ts says unlisten is sync, but the JS runtime returns a Promise.
  const runtimeUnlisten: RuntimeUnlistenFn = unlisten;
  let called = false;

  return () => {
    if (called) return;
    called = true;

    try {
      void Promise.resolve(runtimeUnlisten()).catch((error: unknown) => {
        reportUnlistenError(eventName, error);
      });
    } catch (error) {
      reportUnlistenError(eventName, error);
    }
  };
}

function reportUnlistenError(eventName: string, error: unknown) {
  const eventPluginInternals: unknown = Reflect.get(globalThis, "__TAURI_EVENT_PLUGIN_INTERNALS__");
  const expectedDevCleanupNoise =
    error instanceof TypeError && error.message.includes("unregisterListener") && eventPluginInternals == null;
  if (expectedDevCleanupNoise) return;
  console.warn(`Failed to unlisten backend event ${eventName}:`, error);
}
