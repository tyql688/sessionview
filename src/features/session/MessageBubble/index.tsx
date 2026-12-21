import { useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import type { Message, Provider } from "@/lib/types";
import { ProviderIcon, UserIcon } from "@/components/icons";
import { useI18n } from "@/i18n/index";
import { parseTimestamp } from "@/lib/formatters";
import { extractImages, sanitizeMessageForClipboard } from "@/lib/message-content";
import { ImagePreview, isLocalPath, LocalImage, RemoteImage } from "@/features/session/MessageBubble/ImagePreview";
import { ThinkingBlock } from "@/features/session/MessageBubble/ThinkingBlock";
import { CopyMessageButton, TokenUsageDisplay } from "@/features/session/MessageBubble/TokenUsage";
import { ToolMessage } from "@/features/session/MessageBubble/ToolMessage";
import { useAnchoredExpand } from "@/features/session/MessageBubble/useAnchoredExpand";
import { isSystemContent } from "@/features/session/hooks";

// The markdown engine (markdown-it + shiki/katex/mermaid plugins) is by far
// the heaviest frontend dependency — load it on demand so the app shell and
// explorer render without it. The fetch starts as soon as the session feature
// chunk evaluates (below), racing the session-open IPC instead of waiting for
// the first bubble to mount.
const markdownModulePromise = import("@/features/session/timeline/Markdown");

/// Resolves once the markdown chunk is loaded, sync-true afterwards.
/// SessionView holds its first paint on this: the Suspense fallback (raw text)
/// has different geometry than rendered markdown, so letting bubbles paint
/// before the chunk arrives reflows the whole timeline (measured CLS ~0.44 on
/// first open) — the "bubbles change after opening" glitch.
export const markdownChunkReady: { loaded: boolean; promise: Promise<void> } = {
  loaded: false,
  promise: markdownModulePromise.then(
    () => {
      markdownChunkReady.loaded = true;
    },
    (error) => {
      // Chunk failed (dev server restart, corrupted install): bubbles fall
      // back to raw text — degraded but readable. Don't block opening forever.
      console.warn("markdown chunk failed to load:", error);
      markdownChunkReady.loaded = true;
    },
  ),
};

// NOT React.lazy: lazy suspends on first mount even when its promise has
// already resolved (native import promises carry no status), so every bubble
// would commit the raw-text fallback once and then swap — the exact reflow
// the gate exists to prevent. Every MessageBubble mounts under SessionView's
// markdownChunkReady gate, so this is assigned before any bubble renders.
let Markdown: typeof import("@/features/session/timeline/Markdown")["Markdown"] | null = null;
void markdownModulePromise.then((module) => {
  Markdown = module.Markdown;
});

const SYSTEM_SUBTYPE_CONFIG: Record<
  string,
  { icon: string; labelKey: string; cls: string; collapsible?: boolean; hideCollapsedDetail?: boolean }
> = {
  turn_duration: {
    icon: "\u23F1",
    labelKey: "system.turnDuration",
    cls: "sys-duration",
    collapsible: true,
  },
  compact_boundary: {
    icon: "\u2702",
    labelKey: "system.compact",
    cls: "sys-compact",
    collapsible: true,
  },
  microcompact_boundary: {
    icon: "\u2702",
    labelKey: "system.microcompact",
    cls: "sys-compact",
    collapsible: true,
  },
  stop_hook_summary: {
    icon: "\u2699",
    labelKey: "system.hooks",
    cls: "sys-hook",
    collapsible: true,
  },
  api_error: { icon: "\u26A0", labelKey: "system.apiError", cls: "sys-error" },
  away_summary: {
    icon: "\u23F8",
    labelKey: "system.awaySummary",
    cls: "sys-info",
  },
  scheduled_task_fire: {
    icon: "\u23F0",
    labelKey: "system.scheduledTask",
    cls: "sys-info",
  },
  task_status: {
    icon: "\uD83D\uDCCB",
    labelKey: "system.taskStatus",
    cls: "sys-info",
    collapsible: true,
  },
  task_status_error: {
    icon: "\uD83D\uDCCB",
    labelKey: "system.taskStatus",
    cls: "sys-error",
    collapsible: true,
  },
  subagent_task: {
    icon: "\uD83E\uDD16",
    labelKey: "system.subagentTask",
    cls: "sys-info",
    collapsible: true,
  },
  subagent_report: {
    icon: "\uD83E\uDD16",
    labelKey: "system.subagentReport",
    cls: "sys-info",
    collapsible: true,
  },
  subagent_settled: {
    icon: "\uD83E\uDD16",
    labelKey: "system.subagentSettled",
    cls: "sys-info",
    collapsible: true,
  },
  skill_activation: {
    icon: "\u26A1",
    labelKey: "system.skillActivation",
    cls: "sys-info",
    collapsible: true,
  },
  kimi_context: {
    icon: "\u2699",
    labelKey: "system.kimiContext",
    cls: "sys-info",
    collapsible: true,
  },
  model_fallback: {
    icon: "\uD83D\uDD00",
    labelKey: "system.modelFallback",
    cls: "sys-info",
  },
  pr_link: { icon: "\uD83D\uDD17", labelKey: "system.prLink", cls: "sys-info" },
  agent_mail: {
    icon: "\u2709",
    labelKey: "system.agentMail",
    cls: "sys-info",
    collapsible: true,
  },
  error: { icon: "\u26A0", labelKey: "system.error", cls: "sys-error" },
  turn_aborted: {
    icon: "\u23F9",
    labelKey: "system.turnAborted",
    cls: "sys-error",
  },
  // Kimi turn and step lifecycle (`[turn_<reason>]`, `[step_interrupted]`,
  // `[retry]`): the detail is the reason or error text.
  turn_cancelled: {
    icon: "\u23F9",
    labelKey: "system.turnCancelled",
    cls: "sys-error",
  },
  turn_failed: {
    icon: "\u26A0",
    labelKey: "system.turnFailed",
    cls: "sys-error",
    collapsible: true,
  },
  turn_blocked: {
    icon: "\u26D4",
    labelKey: "system.turnBlocked",
    cls: "sys-error",
    collapsible: true,
  },
  step_interrupted: {
    icon: "\u23F9",
    labelKey: "system.stepInterrupted",
    cls: "sys-error",
  },
  // DSH turn outcomes beyond Kimi's: a crash-orphaned turn closed on resume,
  // an output-token ceiling, and a plugin-defined reason (`[turn_ended] <kind>`).
  turn_interrupted: {
    icon: "\u23F9",
    labelKey: "system.turnInterrupted",
    cls: "sys-error",
  },
  turn_max_tokens: {
    icon: "\u26A0",
    labelKey: "system.turnMaxTokens",
    cls: "sys-info",
  },
  turn_ended: {
    icon: "\u23F9",
    labelKey: "system.turnEnded",
    cls: "sys-info",
  },
  retry: {
    icon: "\uD83D\uDD01",
    labelKey: "system.retry",
    cls: "sys-info",
  },
  // DSH sessions the user referenced, one label per line.
  session_reference: {
    icon: "\uD83D\uDCCE",
    labelKey: "system.sessionReference",
    cls: "sys-info",
    collapsible: true,
  },
  // DSH files the harness presented to the user, one per line.
  deliverables: {
    icon: "\uD83D\uDCE6",
    labelKey: "system.deliverables",
    cls: "sys-info",
    collapsible: true,
  },
  // Claude Code permission-mode changes (`[mode] plan`).
  mode: {
    icon: "\uD83D\uDEE1",
    labelKey: "system.permissionMode",
    cls: "sys-info",
  },
  reasoning_effort: { icon: "\u2699", labelKey: "system.reasoningEffort", cls: "sys-info" },
  agents_killed: { icon: "\u23F9", labelKey: "system.agentsStopped", cls: "sys-info" },
  informational: {
    icon: "\u2139",
    labelKey: "system.informational",
    cls: "sys-info",
    collapsible: true,
  },
  // Codex thread goal: the detail is the goal's JSON snapshot.
  goal: {
    icon: "\uD83C\uDFAF",
    labelKey: "system.goal",
    cls: "sys-info",
    collapsible: true,
    hideCollapsedDetail: true,
  },
  context_compacted: {
    icon: "\u2702",
    labelKey: "system.contextCompacted",
    cls: "sys-compact",
    collapsible: true,
    hideCollapsedDetail: true,
  },
  // Grok/Pi compaction summaries \u2014 same collapsed treatment as Codex's
  // context_compacted marker instead of a wall of summary text.
  Compaction: {
    icon: "\u2702",
    labelKey: "system.contextCompacted",
    cls: "sys-compact",
    collapsible: true,
    hideCollapsedDetail: true,
  },
};

const LEGACY_LOCAL_COMMAND_PREFIX = "[local_command]";

function SystemMessage(props: { content: string }) {
  const { t } = useI18n();
  const [expanded, setExpanded] = useState(false);
  const anchoredExpand = useAnchoredExpand();
  const match = props.content.match(/^\[(\w+)\]\s*(.*)/s);
  const config = match ? SYSTEM_SUBTYPE_CONFIG[match[1]] : undefined;
  if (!match || !config) {
    return <div className="msg-system">{props.content}</div>;
  }

  const detail = match[2].trim();
  // Turn boundaries and away summaries get dedicated treatments: a hairline
  // divider and a reading card — the generic tag row fits neither.
  if (match[1] === "turn_duration") {
    return <TurnDivider detail={detail} />;
  }
  if (match[1] === "away_summary") {
    return (
      <div className="sys-away">
        <button
          type="button"
          className="sys-away-toggle"
          aria-expanded={expanded}
          onClick={(event) => anchoredExpand(event.currentTarget, () => setExpanded((v) => !v))}
        >
          <span className="sys-away-title">
            <span aria-hidden="true">{"\u23F8"}</span>
            <span>{t("system.awaySummary")}</span>
          </span>
          <span className={`sys-chevron${expanded ? " sys-chevron-open" : ""}`} aria-hidden="true">
            {"\u203A"}
          </span>
        </button>
        {expanded && <div className="sys-away-body">{detail}</div>}
      </div>
    );
  }
  const collapsible = detail.length > 0 && (config.collapsible === true || detail.includes("\n"));
  const summary = collapsible && !config.hideCollapsedDetail ? (detail.split("\n", 1)[0] ?? "") : detail;

  if (!collapsible) {
    return (
      <div className={`msg-system msg-system-tag ${config.cls}`}>
        <span className="sys-icon">{config.icon}</span>
        <span className="sys-label">{t(config.labelKey)}</span>
        <span className="sys-detail">{detail}</span>
      </div>
    );
  }

  // Long payloads (hook output, compaction summaries) collapse to one quiet
  // row; the full text renders only on demand.
  return (
    <div className={`msg-system-block ${config.cls}`}>
      <Button
        variant="ghost"
        type="button"
        className="msg-system msg-system-tag msg-system-toggle h-auto justify-start active:translate-y-0"
        aria-expanded={expanded}
        onClick={(event) => anchoredExpand(event.currentTarget, () => setExpanded((v) => !v))}
      >
        <span className="sys-icon">{config.icon}</span>
        <span className="sys-label">{t(config.labelKey)}</span>
        <span className="sys-detail">{expanded || config.hideCollapsedDetail ? "" : summary}</span>
        <span className={`sys-chevron${expanded ? " sys-chevron-open" : ""}`} aria-hidden="true">
          {"\u203A"}
        </span>
      </Button>
      {expanded && <pre className="msg-system-body">{detail}</pre>}
    </div>
  );
}

/** "[turn_duration] 83.4s, 12 messages" as a quiet hairline between turns. */
function TurnDivider(props: { detail: string }) {
  const { t } = useI18n();
  const parsed = props.detail.match(/^(\d+(?:\.\d+)?)s, (\d+) messages$/);
  const label = parsed
    ? `${formatTurnSeconds(Number(parsed[1]))} \u00B7 ${t("system.turnMessages", { count: Number(parsed[2]) })}`
    : props.detail;
  return (
    <div className="sys-turn-divider">
      <span className="sys-turn-divider-label">
        <span aria-hidden="true">{"\u23F1"}</span>
        {label}
      </span>
    </div>
  );
}

function formatTurnSeconds(seconds: number): string {
  if (!Number.isFinite(seconds)) return "";
  if (seconds < 60) return `${seconds.toFixed(1)}s`;
  const minutes = Math.floor(seconds / 60);
  const rest = Math.round(seconds % 60);
  return `${minutes}m ${rest}s`;
}

export function MessageBubble(props: { message: Message; provider?: Provider; parentSessionId?: string }) {
  const [previewImage, setPreviewImage] = useState<{
    src: string;
    source?: string;
  } | null>(null);

  const isEmpty = (): boolean => {
    const msg = props.message;
    if (msg.role === "tool") {
      // Hide tool_result entries (toulu_ IDs from Anthropic API)
      if (msg.tool_name?.startsWith("toolu_") && !msg.tool_metadata) {
        return true;
      }
      return !msg.content && !msg.tool_input && !msg.tool_name;
    }
    return !msg.content || msg.content.trim().length === 0;
  };

  const hasLegacyLocalCommandPrefix = () => props.message.content.trimStart().startsWith(LEGACY_LOCAL_COMMAND_PREFIX);

  const isCommandMessage = () =>
    props.message.message_kind === "command_input" ||
    props.message.message_kind === "command_output" ||
    ((props.message.role === "user" || props.message.role === "assistant") && hasLegacyLocalCommandPrefix());

  const displayContent = useMemo(() => {
    if (!hasLegacyLocalCommandPrefix()) return props.message.content;
    return props.message.content.trimStart().slice(LEGACY_LOCAL_COMMAND_PREFIX.length).trimStart();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.message.content]);

  const rendersMarkdown = () =>
    props.message.role !== "tool" && props.message.role !== "system" && !isEmpty() && !isSystemContent(props.message);

  const copyText = useMemo(
    () => (rendersMarkdown() ? sanitizeMessageForClipboard(displayContent) : ""),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [props.message, displayContent],
  );
  // The backend embeds images as `[Image: source: …]` text placeholders that
  // the markdown renderer doesn't understand — strip them out and render the
  // image strip separately below the prose.
  const { markdown: displayMarkdown, images } = useMemo(() => extractImages(displayContent), [displayContent]);
  const msgTs = useMemo(() => {
    const ts = props.message.timestamp;
    if (!ts) return null;
    const ms = parseTimestamp(ts);
    if (!ms) return null;
    const d = new Date(ms);
    return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  }, [props.message.timestamp]);

  if (isEmpty() || isSystemContent(props.message)) return null;

  return (
    <>
      {props.message.role !== "tool" ? (
        props.message.role !== "system" ? (
          <>
            <div className={`msg-row msg-row-${props.message.role}`}>
              <div
                className={`msg-avatar msg-avatar-${props.message.role}${props.message.role === "assistant" ? ` ${props.provider ?? "claude"}` : ""}`}
              >
                {props.message.role === "user" ? (
                  <UserIcon />
                ) : (
                  <ProviderIcon provider={props.provider ?? "claude"} size={20} />
                )}
              </div>
              <div
                className={`msg-bubble msg-bubble-${props.message.role}${isCommandMessage() ? " msg-bubble-command" : ""}`}
              >
                {Markdown ? (
                  <Markdown text={displayMarkdown} />
                ) : (
                  <div className="whitespace-pre-wrap">{displayMarkdown}</div>
                )}
                {images.length > 0 && (
                  <div className="msg-image-strip">
                    {images.map((image, i) =>
                      image.source === null ? null : isLocalPath(image.source) ? (
                        <LocalImage
                          key={i}
                          path={image.source}
                          onPreview={(src, source) => setPreviewImage({ src, source })}
                        />
                      ) : (
                        <RemoteImage
                          key={i}
                          src={image.source}
                          onPreview={(src, source) => setPreviewImage({ src, source })}
                        />
                      ),
                    )}
                  </div>
                )}
                <CopyMessageButton content={displayContent} copyText={copyText} />
                {msgTs && (
                  <div className="msg-bubble-footer">
                    <span className="msg-bubble-ts">{msgTs}</span>
                  </div>
                )}
              </div>
            </div>
            {props.message.role === "assistant" && (props.message.token_usage || props.message.model) && (
              <div className="msg-token-row">
                {props.message.model && <span className="msg-model-label">{props.message.model}</span>}
                {props.message.token_usage && <TokenUsageDisplay usage={props.message.token_usage!} />}
              </div>
            )}
          </>
        ) : props.message.content.startsWith("[thinking]\n") ? (
          <ThinkingBlock content={props.message.content.slice("[thinking]\n".length)} />
        ) : (
          <SystemMessage content={props.message.content} />
        )
      ) : (
        <ToolMessage message={props.message} provider={props.provider} parentSessionId={props.parentSessionId} />
      )}
      {previewImage && (
        <ImagePreview src={previewImage.src} source={previewImage.source} onClose={() => setPreviewImage(null)} />
      )}
    </>
  );
}
