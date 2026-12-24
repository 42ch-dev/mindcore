// Searchable Provider/model combobox on `nsh/base`'s Combobox (`filterable={false}`):
// the app filters, counts, chip-filters and groups SelectorModels itself, and renders
// provider chips above the scrolling list inside the popup.
import { computed, host, mount, signal, Text, View, windowSize } from "nsh";
import { Combobox, Dialog } from "nsh/base";
import type { SelectEntry, SelectItem } from "nsh/base";
import {
  filterModelsByProvider,
  filterModelsByQuery,
  groupModelsByProvider,
  modelProviderCounts,
  type SelectorModel,
} from "../state/consent";
import { focusRing, tokens } from "./Window";

const mono = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';

export interface ModelPickerProps {
  models: readonly SelectorModel[];
  value: string | null;
  onChange: (key: string) => void;
  /** Base testID; the search input is `${testID}-input`. */
  testID: string;
  label?: string;
  /** Narrow layout hint; falls back to window width <= 479. */
  narrow?: boolean;
  /** Optional stacked layout hint (treated as narrow when `narrow` is unset). */
  stacked?: boolean;
}

const labelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const inputStyle = {
  flex: 1,
  minWidth: 0,
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18,
  color: tokens.ink,
} as const;

const popupStyle = {
  flexDirection: "column-reverse",
  backgroundColor: tokens.paper,
  borderWidth: 1,
  borderColor: tokens.control,
  borderRadius: 8,
} as const;

const groupStyle = {
  backgroundColor: tokens.panel,
  borderTopWidth: 1,
  borderTopColor: tokens.separator,
  paddingHorizontal: 12,
  paddingTop: 14,
  paddingBottom: 6,
} as const;

const groupTitleStyle = {
  fontFamily: tokens.sans,
  fontSize: 11.5,
  fontWeight: 600,
  lineHeight: 16,
  color: tokens.inkLabel,
} as const;

const itemStyle = {
  paddingHorizontal: 12,
  paddingVertical: 9,
} as const;

export function ModelPicker(props: ModelPickerProps) {
  const open = signal(false);
  const query = signal("");
  const chip = signal<string | null>(null);
  const narrow = computed(() => props.narrow ?? props.stacked ?? windowSize().width <= 479);
  const byKey = computed(() => new Map(props.models.map((model) => [model.key, model])));
  const queryMatches = computed(() => filterModelsByQuery(props.models, query()));
  const chips = computed(() => modelProviderCounts(props.models, query()));
  const groups = computed(() =>
    groupModelsByProvider(filterModelsByProvider(queryMatches(), chip())),
  );
  const items = computed<SelectItem[]>(() =>
    groups().flatMap((group) =>
      group.models.map((model) => ({
        value: model.key,
        title: model.provider ? `${model.provider} / ${model.modelId}` : model.label,
        group: group.provider,
      })),
    ),
  );
  const clearFilters = () => {
    query.set("");
    chip.set(null);
  };
  const chipStyle = (active: boolean) => ({
    flexDirection: "row",
    alignItems: "center",
    flexShrink: 0,
    paddingHorizontal: 9,
    paddingVertical: 3,
    borderRadius: 999,
    borderWidth: 1,
    borderColor: active ? tokens.accent : tokens.control,
    backgroundColor: active ? tokens.accentBed : tokens.paper,
  } as const);

  return (
    <View style={{ width: "100%", minWidth: 0, gap: 6 }}>
      <Text testID={`${props.testID}-label`} style={labelStyle}>
        {props.label ?? "Provider 与模型"}
      </Text>
      <Combobox
        testID={props.testID}
        inputTestID={`${props.testID}-input`}
        accessibilityLabel={props.label ?? "Provider 与模型"}
        items={items()}
        filterable={false}
        query={query()}
        onQueryChange={(event) => query.set(event.query)}
        open={open()}
        onOpenChange={(event) => {
          open.set(event.open);
          if (!event.open) clearFilters();
        }}
        value={props.value === null ? [] : [props.value]}
        onChange={(event) => {
          if (event.value.length > 0) props.onChange(event.value[0]);
        }}
        placeholder="搜索 Provider 或模型…"
        style={{
          flexDirection: "row",
          alignItems: "center",
          gap: 6,
          minHeight: 40,
          width: "100%",
          paddingLeft: 12,
          paddingRight: 8,
          borderWidth: 1,
          borderColor: open() ? tokens.accent : tokens.control,
          borderRadius: 8,
          backgroundColor: tokens.paper,
        }}
        inputStyle={inputStyle}
        popupStyle={popupStyle}
        listStyle={{ maxHeight: narrow() ? 224 : 276 }}
        itemStyle={itemStyle}
        groupStyle={groupStyle}
        triggerButton={
          <View style={{ padding: 4, flexShrink: 0 }}>
            <Text style={{ fontFamily: tokens.sans, fontSize: 12, lineHeight: 16, color: tokens.inkLabel }}>
              ▾
            </Text>
          </View>
        }
        suffix={
          <If when={query() !== "" || chip() !== null}>
            <View
              testID={`${props.testID}-clear`}
              role="button"
              accessibilityLabel="清空搜索"
              focusable={false}
              focusVisibleStyle={focusRing}
              onPress={clearFilters}
              style={{ paddingHorizontal: 6, paddingVertical: 4, borderRadius: 999, flexShrink: 0 }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 13, lineHeight: 16, color: tokens.inkSecondary }}>
                ×
              </Text>
            </View>
          </If>
        }
        footer={
          <View
            testID={`${props.testID}-chips`}
            role="group"
            accessibilityLabel="按 Provider 筛选"
            style={{
              flexDirection: "row",
              flexWrap: "wrap",
              gap: 6,
              paddingHorizontal: 12,
              paddingVertical: 8,
              backgroundColor: tokens.rail,
            }}
          >
            <View
              testID={`${props.testID}-chip-all`}
              role="button"
              focusable={false}
              accessibilityLabel="全部"
              accessibilityState={{ pressed: chip() === null }}
              focusVisibleStyle={focusRing}
              onPress={() => chip.set(null)}
              style={chipStyle(chip() === null)}
            >
              <Text style={{
                fontFamily: tokens.sans, fontSize: 11.5, lineHeight: 16,
                color: chip() === null ? tokens.accent : tokens.inkSecondary,
                fontWeight: chip() === null ? 600 : 400,
              }}>
                {`全部 ${queryMatches().length}`}
              </Text>
            </View>
            <Each of={chips()} key={(entry) => entry.provider}>
              {(entry) => (
                <View
                  testID={`${props.testID}-chip-${entry().provider}`}
                  role="button"
                  focusable={false}
                  accessibilityLabel={entry().provider}
                  accessibilityState={{ pressed: chip() === entry().provider }}
                  focusVisibleStyle={focusRing}
                  onPress={() => chip.set(chip() === entry().provider ? null : entry().provider)}
                  style={chipStyle(chip() === entry().provider)}
                >
                  <Text style={{
                    fontFamily: tokens.sans, fontSize: 11.5, lineHeight: 16,
                    color: chip() === entry().provider ? tokens.accent : tokens.inkSecondary,
                    fontWeight: chip() === entry().provider ? 600 : 400,
                  }}>
                    {`${entry().provider} ${entry().count}`}
                  </Text>
                </View>
              )}
            </Each>
          </View>
        }
        renderGroup={(group) => <Text style={groupTitleStyle}>{group.title}</Text>}
        renderItem={(entry: SelectEntry) => {
          const model = () => byKey().get(entry.value);
          return (
            <If when={model()}>
              {(item) => (
                <View
                  testID={`${props.testID}-option-${entry.index}`}
                  style={{ flexDirection: "row", alignItems: "flex-start", justifyContent: "space-between", gap: 8 }}
                >
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <Text style={{
                      fontFamily: item().modelId === "默认模型" ? tokens.sans : mono,
                      fontSize: 12.5, lineHeight: 18, color: tokens.ink,
                    }}>
                      {item().modelId}
                    </Text>
                    <Text style={{
                      fontFamily: tokens.sans, fontSize: 11.5, lineHeight: 15.5, color: tokens.inkSecondary,
                    }}>
                      {item().sub}
                    </Text>
                  </View>
                  <If when={props.value === entry.value}>
                    <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, fontWeight: 600, lineHeight: 18, color: tokens.accent }}>
                      ✓
                    </Text>
                  </If>
                </View>
              )}
            </If>
          );
        }}
        empty={
          <View
            testID={`${props.testID}-empty`}
            style={{ paddingHorizontal: 16, paddingVertical: 20, alignItems: "center", gap: 10 }}
          >
            <Text testID={`${props.testID}-empty-text`} style={{
              fontFamily: tokens.sans, fontSize: 13, lineHeight: 19, color: tokens.inkSecondary,
            }}>
              {`没有匹配「${query().trim()}」的模型${chip() !== null ? `（${chip()}）` : ""}`}
            </Text>
            <View
              testID={`${props.testID}-empty-clear`}
              role="button"
              focusable={false}
              focusVisibleStyle={focusRing}
              onPress={clearFilters}
              style={{
                paddingHorizontal: 12, paddingVertical: 5, borderRadius: 6,
                borderWidth: 1, borderColor: tokens.control, backgroundColor: tokens.paper,
              }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18, color: tokens.accent }}>
                清空搜索条件
              </Text>
            </View>
          </View>
        }
      />
    </View>
  );
}

export default ModelPicker;

// Test entry hook: `nsh/test`'s `open()` mounts a standalone entry module and Task 3's
// owned scope permits no extra fixture file. Mounts only when `host.params` carries the
// test flag; ordinary imports and `App.tsx` (params `{}`) never mount it.
function ModelPickerTestEntry() {
  const models = (host.params.models ?? []) as unknown as SelectorModel[];
  const selected = signal<string | null>(
    typeof host.params.initialKey === "string" ? host.params.initialKey : null,
  );
  const dialogOpen = signal(true);
  const activeLabel = computed(() => models.find((m) => m.key === selected())?.label ?? "");
  return (
    <View style={{ flex: 1, justifyContent: "center", padding: 12, backgroundColor: tokens.paper }}>
      <Text testID="fixture-active-label" style={{ fontFamily: tokens.sans, fontSize: 12, color: tokens.inkLabel }}>
        {activeLabel()}
      </Text>
      <If when={dialogOpen()}>
        <Dialog
          testID="fixture-dialog"
          open={true}
          animation="none"
          onCancel={() => dialogOpen.set(false)}
          accessibilityLabel="测试弹窗"
          style={{ width: "100%", maxWidth: 480, padding: 16, backgroundColor: tokens.paper }}
        >
          <View style={{ width: "100%", gap: 12 }}>
            <ModelPicker
              testID="mp"
              models={models}
              value={selected()}
              onChange={(key) => selected.set(key)}
              narrow={typeof host.params.narrow === "boolean" ? host.params.narrow : undefined}
              stacked={typeof host.params.stacked === "boolean" ? host.params.stacked : undefined}
            />
          </View>
        </Dialog>
      </If>
    </View>
  );
}

if (host.params.modelPickerFixture === true) {
  mount(ModelPickerTestEntry);
}
