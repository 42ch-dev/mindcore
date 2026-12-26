// Always-visible reading search bar for the Mind Viewer workbench.
import { computed, Text, View } from "nsh";
import { Input } from "nsh/base";
import type { InputRef } from "nsh";
import { focusRing, hoverWash, tokens } from "./Window";

export interface SearchBarProps {
  query: string;
  onQueryChange: (next: string) => void;
  onClear: () => void;
  matchCount?: number | null;
  inputRef?: (node: InputRef | null) => void;
}

export function SearchBar(props: SearchBarProps) {
  const hasQuery = computed(() => props.query.trim().length > 0);

  return (
    <View
      testID="workbench-search-row"
      style={{
        flexDirection: "row",
        flexWrap: "wrap",
        alignItems: "center",
        gap: 8,
        width: "100%",
        minWidth: 0,
      }}
    >
      <View
        style={{
          flex: 1,
          minWidth: 180,
          flexDirection: "row",
          alignItems: "center",
          gap: 6,
        }}
      >
        <Input
          ref={props.inputRef}
          testID="workbench-search-input"
          accessibilityLabel="搜索 Mind 内容"
          placeholder="搜索记忆、知识或认知…"
          value={props.query}
          onChange={(event) => props.onQueryChange(event.value)}
          autoCapitalize="none"
          focusVisibleStyle={focusRing}
          style={{
            flex: 1,
            minWidth: 0,
            minHeight: 34,
            fontFamily: tokens.sans,
            fontSize: 13,
            lineHeight: 20,
            color: tokens.ink,
            backgroundColor: tokens.paper,
            borderWidth: 1,
            borderColor: tokens.control,
            borderRadius: 8,
            paddingHorizontal: 12,
            paddingVertical: 6,
            placeholderColor: tokens.inkLabel,
            caretColor: tokens.accent,
          }}
        />
        <If when={hasQuery()}>
          <View
            testID="workbench-search-clear"
            role="button"
            accessibilityLabel="清空搜索"
            onPress={props.onClear}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={{
              flexShrink: 0,
              minWidth: 30,
              minHeight: 34,
              paddingHorizontal: 8,
              borderRadius: 8,
              borderWidth: 1,
              borderColor: tokens.control,
              backgroundColor: tokens.paper,
              alignItems: "center",
              justifyContent: "center",
            }}
          >
            <Text
              style={{
                fontFamily: tokens.sans,
                fontSize: 14,
                lineHeight: 18,
                color: tokens.inkSecondary,
              }}
            >
              ×
            </Text>
          </View>
        </If>
      </View>
      <If when={hasQuery() && props.matchCount !== undefined && props.matchCount !== null}>
        <Text
          testID="workbench-search-count"
          accessibilityLiveRegion="polite"
          style={{
            flexShrink: 0,
            fontFamily: tokens.sans,
            fontSize: 12.5,
            lineHeight: 18.75,
            color: tokens.inkLabel,
          }}
        >
          {`找到 ${props.matchCount} 条`}
        </Text>
      </If>
    </View>
  );
}
