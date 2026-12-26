// In-flow pending Memory candidate review queue. Supports Option 2a pure-SQLite review in
// `shared_sqlite` mode, keeping adopt/dismiss buttons enabled while honestly disclosing mode rules.
import { cleanup, signal, Text, View } from "nsh";
import type { MindcoreClient } from "mindcore";
import type { AccessMode } from "../state/minds";
import { loadPassages, type Passage } from "../state/reading";
import type { PendingCandidate } from "../state/workbench";
import { PassageCard } from "./Passage";
import { focusRing, hoverWash, tokens } from "./Window";

const mono = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';

const metaStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const noteStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkSecondary,
} as const;

const neutralTagStyle = {
  fontFamily: tokens.sans,
  fontSize: 11.5,
  lineHeight: 18,
  color: tokens.inkSecondary,
  backgroundColor: tokens.paper,
  borderWidth: 1,
  borderColor: tokens.separator,
  paddingHorizontal: 6,
  borderRadius: 9999,
} as const;

function readableKind(kind: string | null): string | null {
  switch (kind) {
    case "observation":
      return "观察";
    case "decision":
      return "决定";
    case "fact":
      return "事实";
    case "event":
      return "事件";
    case "preference":
      return "偏好";
    case "note":
      return "记录";
    case "concurrent":
      return "并发记录";
    default:
      return null;
  }
}

function CandidateEvidence(props: {
  mindId: string;
  client?: MindcoreClient | null;
  candidate: PendingCandidate;
}) {
  const passages = signal<Passage[]>([]);
  const failed = signal(false);

  if (!props.candidate.sourceExcerpt && props.candidate.evidence.length > 0) {
    let active = true;
    cleanup(() => { active = false; });
    void loadPassages(props.mindId, props.candidate.evidence, { client: props.client }).then(
      (read) => { if (active) passages.set(read); },
      () => { if (active) failed.set(true); },
    );
  }

  return (
    <View style={{ gap: 6 }}>
      <If when={props.candidate.sourceExcerpt}>
        {(excerpt) => (
          <PassageCard passage={{ path: props.candidate.path, text: excerpt() }} />
        )}
      </If>
      <If when={!props.candidate.sourceExcerpt && passages().length > 0}>
        <Each of={passages()} key={(_passage, idx) => idx}>
          {(passage) => <PassageCard passage={passage()} />}
        </Each>
      </If>
      <If when={!props.candidate.sourceExcerpt && failed()}>
        <Text style={noteStyle}>暂时无法读取原文依据。</Text>
      </If>
    </View>
  );
}

function CandidateRow(props: {
  mindId: string;
  client?: MindcoreClient | null;
  candidate: PendingCandidate;
  index: number;
  actionsDisabled: boolean;
  busyAction: "adopt" | "dismiss" | null;
  onAdopt: (candidate: PendingCandidate) => void;
  onDismiss: (candidate: PendingCandidate) => void;
}) {
  const expanded = signal(false);
  const hasEvidence = !!(props.candidate.sourceExcerpt || props.candidate.evidence.length > 0);
  const kindLabel = readableKind(props.candidate.kind);

  return (
    <View
      testID={`candidate-row-${props.index}`}
      style={{
        backgroundColor: tokens.panel,
        borderWidth: 1,
        borderColor: tokens.separator,
        borderRadius: 8,
        padding: 12,
        gap: 8,
      }}
    >
      <Text
        style={{
          fontFamily: tokens.sans,
          fontSize: 15,
          lineHeight: 24,
          color: tokens.ink,
        }}
      >
        {props.candidate.text}
      </Text>
      <View
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          alignItems: "center",
          columnGap: 8,
          rowGap: 2,
        }}
      >
        <If when={kindLabel}>
          {(label) => <Text style={neutralTagStyle}>{label()}</Text>}
        </If>
        <If when={props.candidate.date}>
          {(date) => <Text style={metaStyle}>{date()}</Text>}
        </If>
        <If when={props.candidate.path}>
          {(path) => (
            <Text style={{ ...metaStyle, fontFamily: mono }}>{path()}</Text>
          )}
        </If>
      </View>

      <If when={expanded() && hasEvidence}>
        <CandidateEvidence mindId={props.mindId} client={props.client} candidate={props.candidate} />
      </If>

      <View
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          alignItems: "center",
          gap: 8,
        }}
      >
        <View
          testID={`candidate-adopt-${props.index}`}
          role="button"
          disabled={props.actionsDisabled}
          accessibilityLabel="采纳为记忆"
          accessibilityState={{ disabled: props.actionsDisabled }}
          onPress={props.actionsDisabled ? undefined : () => props.onAdopt(props.candidate)}
          hoverStyle={props.actionsDisabled ? undefined : { backgroundColor: tokens.accentBed }}
          focusVisibleStyle={focusRing}
          style={{
            minHeight: 30,
            paddingHorizontal: 12,
            borderRadius: 8,
            borderWidth: 1,
            borderColor: tokens.control,
            backgroundColor: tokens.paper,
            alignItems: "center",
            justifyContent: "center",
            opacity: props.actionsDisabled ? 0.5 : 1,
          }}
        >
          <Text
            style={{
              fontFamily: tokens.sans,
              fontSize: 12.5,
              fontWeight: 500,
              color: props.actionsDisabled ? tokens.inkSecondary : tokens.accent,
            }}
          >
            {props.busyAction === "adopt" ? "正在处理…" : "采纳为记忆"}
          </Text>
        </View>
        <View
          testID={`candidate-dismiss-${props.index}`}
          role="button"
          disabled={props.actionsDisabled}
          accessibilityLabel="忽略"
          accessibilityState={{ disabled: props.actionsDisabled }}
          onPress={props.actionsDisabled ? undefined : () => props.onDismiss(props.candidate)}
          hoverStyle={props.actionsDisabled ? undefined : hoverWash}
          focusVisibleStyle={focusRing}
          style={{
            minHeight: 30,
            paddingHorizontal: 12,
            borderRadius: 8,
            borderWidth: 1,
            borderColor: tokens.control,
            backgroundColor: tokens.paper,
            alignItems: "center",
            justifyContent: "center",
            opacity: props.actionsDisabled ? 0.5 : 1,
          }}
        >
          <Text
            style={{
              fontFamily: tokens.sans,
              fontSize: 12.5,
              fontWeight: 500,
              color: tokens.inkSecondary,
            }}
          >
            {props.busyAction === "dismiss" ? "正在处理…" : "忽略"}
          </Text>
        </View>
        <If when={hasEvidence}>
          <View
            testID={`candidate-toggle-${props.index}`}
            role="button"
            accessibilityLabel={expanded() ? "收起依据" : "查看依据"}
            accessibilityState={{ expanded: expanded() }}
            onPress={() => expanded.set(!expanded())}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={{
              minHeight: 30,
              paddingHorizontal: 10,
              borderRadius: 6,
              alignItems: "center",
              justifyContent: "center",
            }}
          >
            <Text
              style={{
                fontFamily: tokens.sans,
                fontSize: 12.5,
                fontWeight: 500,
                color: tokens.inkSecondary,
              }}
            >
              {expanded() ? "收起依据" : "查看依据"}
            </Text>
          </View>
        </If>
      </View>
    </View>
  );
}

export interface CandidateQueueProps {
  mindId: string;
  client?: MindcoreClient | null;
  items: readonly PendingCandidate[];
  restricted: boolean;
  accessMode: AccessMode;
  loading: boolean;
  failed: boolean;
  busyId: string | null;
  busyAction: "adopt" | "dismiss" | null;
  onAdopt: (candidate: PendingCandidate) => void;
  onDismiss: (candidate: PendingCandidate) => void;
  onClose: () => void;
}

export function CandidateQueue(props: CandidateQueueProps) {
  function modeNote(): string | null {
    if (props.restricted) {
      return "当前权限无法查看或审核待审候选。";
    }
    if (props.accessMode === "shared_sqlite") {
      return "共享 SQLite 模式下仍可审核待审候选并写入「记忆」；资料导入与知识替代/撤回等版本库写入暂为只读。";
    }
    if (props.accessMode === "read_only") {
      return "只读模式下暂时无法采纳或忽略候选；你可以展开查看原文证据，或先重试获取写入权限。";
    }
    return null;
  }

  // Option 2a: candidate review stays enabled in both `read_write` and `shared_sqlite` modes.
  const reviewBlocked = () => props.restricted || props.accessMode === "read_only" || props.busyId !== null;

  return (
    <View
      testID="candidate-queue-panel"
      accessibilityLabel="待审候选队列"
      style={{ gap: 12 }}
    >
      <View
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
        }}
      >
        <Text
          style={{
            fontFamily: tokens.sans,
            fontSize: 14,
            fontWeight: 600,
            lineHeight: 19.6,
            color: tokens.ink,
          }}
        >
          {`待审候选（${props.items.length}）`}
        </Text>
        <View
          testID="candidate-queue-close"
          role="button"
          accessibilityLabel="返回列表"
          onPress={props.onClose}
          hoverStyle={hoverWash}
          focusVisibleStyle={focusRing}
          style={{
            minHeight: 28,
            paddingHorizontal: 10,
            borderRadius: 6,
            alignItems: "center",
            justifyContent: "center",
          }}
        >
          <Text
            style={{
              fontFamily: tokens.sans,
              fontSize: 12.5,
              fontWeight: 500,
              color: tokens.inkSecondary,
            }}
          >
            返回列表
          </Text>
        </View>
      </View>

      <If when={modeNote()}>
        {(note) => (
          <Text
            testID="candidate-queue-mode-note"
            accessibilityLiveRegion="polite"
            style={noteStyle}
          >
            {note()}
          </Text>
        )}
      </If>

      <If when={props.loading}>
        <Text testID="candidate-queue-loading" accessibilityLiveRegion="polite" style={noteStyle}>
          正在加载待审候选…
        </Text>
      </If>

      <If when={!props.loading && props.failed}>
        <Text testID="candidate-queue-failed" accessibilityLiveRegion="polite" style={noteStyle}>
          暂时无法读取待审候选，请再试一次。
        </Text>
      </If>

      <If when={!props.loading && !props.failed && !props.restricted && props.items.length === 0}>
        <Text testID="candidate-queue-empty" style={noteStyle}>
          当前没有待审候选。
        </Text>
      </If>

      <If when={!props.loading && !props.failed && !props.restricted && props.items.length > 0}>
        <View style={{ gap: 8 }}>
          <Each of={props.items} key={(candidate) => candidate.id}>
            {(candidate, index) => (
              <CandidateRow
                mindId={props.mindId}
                client={props.client}
                candidate={candidate()}
                index={index()}
                actionsDisabled={reviewBlocked()}
                busyAction={props.busyId === candidate().id ? props.busyAction : null}
                onAdopt={props.onAdopt}
                onDismiss={props.onDismiss}
              />
            )}
          </Each>
        </View>
      </If>
    </View>
  );
}
