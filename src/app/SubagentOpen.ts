import type { SessionRef } from "@/lib/types";
import { resolveSubagentSession, type SubagentLookup } from "@/lib/subagent";

export interface OpenSubagentDetail {
  description?: string;
  nickname?: string;
  agentId?: string;
  parentSessionId?: string;
}

export interface OpenSubagentDeps extends SubagentLookup {
  getActiveParentSessionIds: () => string[];
  openSession: (session: SessionRef) => void;
  onLoadFailed: () => void;
  onNotFound: () => void;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function optionalString(detail: Record<string, unknown>, key: keyof OpenSubagentDetail): string | undefined {
  const value = detail[key];
  return typeof value === "string" ? value : undefined;
}

export function openSubagentDetailFromEvent(event: Event): OpenSubagentDetail {
  if (!("detail" in event) || !isRecord(event.detail)) {
    return {};
  }

  return {
    description: optionalString(event.detail, "description"),
    nickname: optionalString(event.detail, "nickname"),
    agentId: optionalString(event.detail, "agentId"),
    parentSessionId: optionalString(event.detail, "parentSessionId"),
  };
}

export async function openSubagent(detail: OpenSubagentDetail, deps: OpenSubagentDeps): Promise<void> {
  const parentIds = detail.parentSessionId ? [detail.parentSessionId] : deps.getActiveParentSessionIds();
  let match: SessionRef | undefined;
  try {
    match = await resolveSubagentSession(parentIds, detail, deps);
  } catch {
    deps.onLoadFailed();
    return;
  }
  if (match) deps.openSession(match);
  else deps.onNotFound();
}

export function createOpenSubagentHandler(deps: OpenSubagentDeps): (event: Event) => void {
  return (event) => {
    void openSubagent(openSubagentDetailFromEvent(event), deps);
  };
}
