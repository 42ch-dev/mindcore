// Decorative harness brand mark: an official SVG path set drawn on a scaled canvas,
// or an initials monogram badge when no official asset exists. Never focusable or labelled.
import { Canvas, Path2D, Text, View } from "nsh";
import { harnessIconOrFallback, harnessMeta } from "../reasoning/hub";
import { rounded, tokens } from "./Window";

export function HarnessIcon(props: {
  entry: string | null | undefined;
  displayName?: string | null;
  size?: number;
  testID?: string;
}) {
  const entry = (props.entry ?? "").trim();
  if (entry.length === 0) return null;
  const size = props.size ?? 16;
  const icon = harnessIconOrFallback(entry, props.displayName ?? null);
  const color = harnessMeta(entry)?.accentColor.light.trim() || tokens.inkSecondary;
  if (icon.kind === "official" && icon.paths.length > 0) {
    const paths = icon.paths;
    return (
      <Canvas
        testID={props.testID}
        focusable={false}
        style={{ width: size, height: size, flexShrink: 0 }}
        draw={(cx, canvasSize) => {
          cx.fillStyle = color;
          cx.strokeStyle = color;
          // Official assets use a 24x24 viewBox; scale it to the drawn canvas size.
          cx.scale(canvasSize.width / 24, canvasSize.height / 24);
          for (const path of paths) {
            const shape = new Path2D(path.d);
            cx.fill(shape, path.fillRule);
            if (path.stroke) {
              cx.lineWidth = path.strokeWidth ?? 1;
              cx.stroke(shape);
            }
          }
        }}
      />
    );
  }
  return (
    <View
      testID={props.testID}
      focusable={false}
      style={{
        width: size,
        height: size,
        borderRadius: rounded.xs,
        backgroundColor: tokens.panel,
        borderWidth: 1,
        borderColor: tokens.separator,
        alignItems: "center",
        justifyContent: "center",
        flexShrink: 0,
      }}
    >
      <Text
        style={{
          fontFamily: tokens.sans,
          fontSize: Math.max(7, Math.round(size * 0.5)),
          fontWeight: 600,
          lineHeight: size - 2,
          color,
        }}
      >
        {(icon.initials ?? "").trim()}
      </Text>
    </View>
  );
}
