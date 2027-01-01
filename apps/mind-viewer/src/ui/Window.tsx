// The window shell: the rail, and one content column beside (or under) it. The design's values
// live here, once, for every surface of this first slice: DESIGN.md's frontmatter is the
// authority, these constants are its inline native reading.
import { computed, Text, View, windowSize } from "nsh";
import type { ViewProps } from "nsh";

export const tokens = {
  paper: "#fbfaf7",
  rail: "#f3f0e9",
  panel: "#f3f0e9",
  ink: "#1f1d19",
  inkSecondary: "#5b564c",
  inkLabel: "#6b6457",
  separator: "#e6e2d8",
  control: "#cfc9bc",
  hover: "#1f1d190b",
  inkOverlay: "#1f1d1947",
  accent: "#2c674c",
  accentPressed: "#23543d",
  accentActive: "#1c4432",
  accentBed: "#e3efe8",
  sans: '-apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", "Noto Sans CJK SC", "Source Han Sans SC", sans-serif',
} as const;

/** The inline reading of DESIGN.md's rounded scale. */
export const rounded = { xs: 4, sm: 8, md: 12, lg: 16, full: 9999 } as const;

/** The keyboard-only ring: a gap in the surface, then two accent pixels two points outside. */
export const focusRing = {
  outlineWidth: 2,
  outlineColor: tokens.accent,
  outlineOffset: 2,
} as const;

/** The hover wash a row or a ghost button takes under the pointer. */
export const hoverWash = { backgroundColor: tokens.hover } as const;

/** A heading that names a Mind: 19px, 17.5px in a narrow window. */
export function headingStyle(narrow: boolean) {
  return {
    fontFamily: tokens.sans,
    fontSize: narrow ? 17.5 : 19,
    fontWeight: 600,
    lineHeight: 25,
    color: tokens.ink,
  } as const;
}

export function useNarrowWindow() {
  return computed(() => windowSize().width <= 719);
}

export function useStackedLayout() {
  return computed(() => windowSize().width <= 479);
}

/**
 * One window: the rail beside the content column at 720px and above, above it below. The content
 * column keeps 32px at each side, 20px below 860px.
 */
export function Window(props: { rail: ViewProps["children"]; children: ViewProps["children"] }) {
  const narrow = useNarrowWindow();
  const side = computed(() => (windowSize().width <= 859 ? 20 : 32));
  return (
    <View
      testID="window"
      style={{
        flex: 1,
        flexDirection: narrow() ? "column" : "row",
        backgroundColor: tokens.paper,
      }}
    >
      {props.rail}
      <View
        style={{
          flex: 1,
          minWidth: 0,
          paddingHorizontal: side(),
          paddingTop: 18,
          paddingBottom: 24,
        }}
      >
        <View style={{ flex: 1, gap: 16 }}>{props.children}</View>
      </View>
    </View>
  );
}

/** The sentence a state reads in the content column. */
export function StateSentence(props: { children: string }) {
  return (
    <Text
      testID="state-sentence"
      style={{
        fontFamily: tokens.sans,
        fontSize: 14,
        lineHeight: 21.7,
        color: tokens.ink,
      }}
    >
      {props.children}
    </Text>
  );
}
