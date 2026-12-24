// The one import sheet: pick a local folder or ZIP, read it here as Markdown, show what is kept
// out, and ask for one consent. Parsing and listing are local and send nothing; only the shell's
// onConfirm, given a ready batch, writes and starts. The first document opens, the rest stay shut.
import { Scroll, Text, View, computed, windowSize } from "nsh";
import { Collapsible, Dialog } from "nsh/base";
import type { Preview, PreviewDocument } from "../intake/preview";
import { importSession, previewSentence, toggleDocument, type SheetProps } from "../state/consent";
import { Consent } from "./Consent";
import { focusRing, hoverWash, tokens, useStackedLayout } from "./Window";

/** The 28% ink the window dims to where the platform draws the dim inside the app. */
const inkOverlay = tokens.inkOverlay;

const heading17 = {
  fontFamily: tokens.sans,
  fontSize: 17,
  fontWeight: 600,
  lineHeight: 22.1,
  color: tokens.ink,
} as const;

const detail13 = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 20.8,
  color: tokens.inkSecondary,
} as const;

const label12 = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const pathMono = {
  fontFamily: 'ui-monospace, "SF Mono", Menlo, Consolas, monospace',
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.ink,
} as const;

const markdown13 = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 22.1,
  color: tokens.inkSecondary,
} as const;

const ghostSmall = {
  minHeight: 30,
  paddingHorizontal: 12,
  borderRadius: 8,
  alignItems: "center",
  justifyContent: "center",
} as const;

const ghostSmallLabel = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 400,
  color: tokens.inkSecondary,
} as const;

export function ImportSheet(props: SheetProps & {
  pickSource: (source: "folder" | "zip") => Promise<Preview | null>;
  previousBatch: string | null;
  onOpenHarnessDialog: () => void;
}) {
  const stacked = useStackedLayout();
  const {
    view, picking, preview, selection, excludedOpen, selector, plan, reset, close, pick, choose, confirm,
  } = importSession(props);

  const summary = computed(() => {
    const current = preview();
    return current === null ? "" : previewSentence(current);
  });
  const sheetHeight = computed(() => Math.max(240, windowSize().height - 48));

  function toggle(path: string) {
    selection.update((current) => toggleDocument(current, path));
  }

  return (
    <Dialog
      testID="import-sheet"
      open={props.open}
      animation="none"
      onCancel={close}
      accessibilityLabel={`导入到「${props.mindName}」`}
      backdropStyle={{ backgroundColor: inkOverlay }}
      style={{
        width: "100%",
        maxWidth: 680,
        maxHeight: sheetHeight(),
        backgroundColor: tokens.paper,
        borderWidth: 1,
        borderColor: tokens.control,
        borderRadius: 12,
      }}
    >
      <Scroll
        style={{ maxHeight: sheetHeight() }}
        contentStyle={{
          paddingHorizontal: stacked() ? 16 : 22,
          paddingVertical: 20,
          gap: 12,
        }}
      >
        <If when={props.previousBatch}>
          <Text testID="previous-batch" accessibilityLiveRegion="polite" style={detail13}>{props.previousBatch}</Text>
        </If>
        <If when={view() === "choose"}>
          <View style={{ gap: 16 }}>
            <Head
              title={`导入到「${props.mindName}」`}
              action="关闭"
              onAction={close}
            />
            <If when={picking()}>
              <Text testID="sheet-busy" style={detail13}>
                正在本地解析…
              </Text>
            </If>
            <If when={!picking()}>
              <View style={{ flexDirection: stacked() ? "column" : "row", gap: 10 }}>
                <SourceButton
                  testID="pick-folder"
                  title="选择文件夹"
                  note=".md / .txt，保留路径"
                  onPress={() => void pick(() => props.pickSource("folder"))}
                />
                <SourceButton
                  testID="pick-zip"
                  title="选择 ZIP"
                  note="在本机读取，不写入磁盘"
                  onPress={() => void pick(() => props.pickSource("zip"))}
                />
              </View>
            </If>
          </View>
        </If>

        <If when={view() === "failed"}>
          <View style={{ gap: 16 }}>
            <Head
              title={`导入到「${props.mindName}」`}
              action="重新选择"
              onAction={reset}
            />
            <Text testID="sheet-failure" style={detail13}>
              本地解析没有完成，请再试一次。
            </Text>
            <View style={{ flexDirection: "row", justifyContent: "flex-end" }}>
              <GhostButton testID="sheet-close" label="关闭" onPress={close} />
            </View>
          </View>
        </If>

        <If when={view() === "preview"}>
          <View style={{ gap: 12 }}>
            <Head
              title={`导入到「${props.mindName}」`}
              detail={summary()}
              action={plan().kind === "unknown" ? undefined : "重新选择"}
              onAction={reset}
            />
            <DocumentList
              documents={preview()?.documents ?? []}
              open={selection().open}
              stacked={stacked()}
              onToggle={toggle}
            />
            <If when={(preview()?.excluded.length ?? 0) > 0}>
              <View style={{ gap: 6 }}>
                <Collapsible
                  open={excludedOpen()}
                  content={
                    <View style={{ gap: 4, marginTop: 6 }}>
                      <Each of={preview()?.excluded ?? []} key="index">
                        {(item, index) => (
                          <View
                            testID={`excluded-item-${index()}`}
                            style={{
                              flexDirection: stacked() ? "column" : "row",
                              alignItems: stacked() ? "stretch" : "baseline",
                              gap: stacked() ? 2 : 10,
                              paddingHorizontal: 10,
                              paddingVertical: 7,
                              backgroundColor: tokens.panel,
                              borderRadius: 6,
                            }}
                          >
                            <Text
                              style={[pathMono, stacked() ? {} : { flex: 1, minWidth: 0 }]}
                            >
                              {item().path}
                            </Text>
                            <Text style={[label12, { flexShrink: 0 }]}>{sizeText(item().bytes)}</Text>
                            <Text style={[label12, { flexShrink: 0 }]}>{item().sentence}</Text>
                          </View>
                        )}
                      </Each>
                    </View>
                  }
                >
                  <View
                    testID="excluded-toggle"
                    role="button"
                    accessibilityState={{ expanded: excludedOpen() }}
                    onPress={() => excludedOpen.set(!excludedOpen())}
                    hoverStyle={hoverWash}
                    focusVisibleStyle={focusRing}
                    style={{
                      flexDirection: "row",
                      alignItems: "center",
                      gap: 6,
                      alignSelf: "flex-start",
                      minHeight: 30,
                      paddingHorizontal: 4,
                      borderRadius: 6,
                    }}
                  >
                    <Text style={[label12, { rotate: excludedOpen() ? 90 : 0 }]}>›</Text>
                    <Text style={label12}>{`${preview()?.excluded.length ?? 0} 项未纳入`}</Text>
                  </View>
                </Collapsible>
              </View>
            </If>
            <Consent
              plan={plan()}
              selector={selector()}
              note={selection().note}
              onNote={(note) => selection.update((current) => ({ ...current, note }))}
              onOpenHarnessDialog={props.onOpenHarnessDialog}
              onClose={close}
              onConfirm={confirm}
            />
          </View>
        </If>
      </Scroll>
    </Dialog>
  );
}

function Head(props: {
  title: string;
  detail?: string;
  action?: "关闭" | "重新选择";
  onAction: () => void;
}) {
  return (
    <View style={{ flexDirection: "row", alignItems: "flex-start", gap: 12 }}>
      <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
        <Text testID="sheet-title" style={heading17}>
          {props.title}
        </Text>
        <If when={props.detail}>
          {(detail) => (
            <Text testID="preview-summary" style={detail13}>
              {detail()}
            </Text>
          )}
        </If>
      </View>
      <If when={props.action}>
        {(action) => <GhostButton testID="sheet-reselect" label={action()} onPress={props.onAction} />}
      </If>
    </View>
  );
}

function GhostButton(props: { testID: string; label: string; onPress: () => void }) {
  return (
    <View
      testID={props.testID}
      role="button"
      onPress={props.onPress}
      hoverStyle={hoverWash}
      focusVisibleStyle={focusRing}
      style={[ghostSmall, { flexShrink: 0 }]}
    >
      <Text style={ghostSmallLabel}>{props.label}</Text>
    </View>
  );
}

function SourceButton(props: { testID: string; title: string; note: string; onPress: () => void }) {
  return (
    <View
      testID={props.testID}
      role="button"
      accessibilityLabel={props.title}
      onPress={props.onPress}
      hoverStyle={{ backgroundColor: tokens.panel }}
      focusVisibleStyle={focusRing}
      style={{
        flex: 1,
        minWidth: 0,
        gap: 2,
        paddingHorizontal: 14,
        paddingVertical: 12,
        borderWidth: 1,
        borderColor: tokens.control,
        borderRadius: 8,
        backgroundColor: tokens.paper,
      }}
    >
      <Text style={{ fontFamily: tokens.sans, fontSize: 14.5, fontWeight: 600, color: tokens.ink }}>
        {props.title}
      </Text>
      <Text style={label12}>{props.note}</Text>
    </View>
  );
}

function DocumentList(props: {
  documents: readonly PreviewDocument[];
  open: readonly string[];
  stacked: boolean;
  onToggle: (path: string) => void;
}) {
  return (
    <View style={{ gap: 2 }}>
      <Each of={props.documents} key={(document) => document.path}>
        {(document, index) => (
          <DocumentRow
            document={document()}
            index={index()}
            open={props.open.includes(document().path)}
            stacked={props.stacked}
            onToggle={() => props.onToggle(document().path)}
          />
        )}
      </Each>
    </View>
  );
}

function DocumentRow(props: {
  document: PreviewDocument;
  index: number;
  open: boolean;
  stacked: boolean;
  onToggle: () => void;
}) {
  return (
    <View style={{ backgroundColor: tokens.panel, borderRadius: 6 }}>
      <Collapsible
        open={props.open}
        content={
          <Scroll
            style={props.stacked ? undefined : { maxHeight: 280 }}
            contentStyle={{ paddingHorizontal: 10, paddingTop: 4, paddingBottom: 12 }}
          >
            <View selectable>
              <Text testID={`doc-body-${props.index}`} style={markdown13}>
                {props.document.text}
              </Text>
            </View>
          </Scroll>
        }
      >
        <View
          testID={`doc-${props.index}`}
          role="button"
          accessibilityState={{ expanded: props.open }}
          onPress={props.onToggle}
          hoverStyle={hoverWash}
          focusVisibleStyle={focusRing}
          style={{
            flexDirection: "row",
            alignItems: "center",
            gap: 8,
            paddingHorizontal: 10,
            paddingVertical: 8,
            borderRadius: 6,
          }}
        >
          <Text
            style={{
              fontFamily: tokens.sans,
              fontSize: 12.5,
              lineHeight: 18.75,
              color: tokens.inkLabel,
              rotate: props.open ? 90 : 0,
            }}
          >
            ›
          </Text>
          <View style={{ flex: 1, minWidth: 0, flexDirection: props.stacked ? "column" : "row", gap: 4 }}>
            <Text style={[pathMono, props.stacked ? {} : { flex: 1, minWidth: 0 }]}>
              {props.document.path}
            </Text>
            <Text style={label12}>
              {`${props.document.eligible ? "" : "已分析过 · "}${sizeText(props.document.bytes)}`}
            </Text>
          </View>
        </View>
      </Collapsible>
    </View>
  );
}

/** A size a user reads, never a number alone: bytes, kilobytes or megabytes. */
function sizeText(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
