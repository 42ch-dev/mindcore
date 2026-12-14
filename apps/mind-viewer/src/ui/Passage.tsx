// One passage of an item: the path it was cut from, and its exact text on its own card.
import { Text, View } from "nsh";
import type { Passage } from "../state/reading";
import { tokens } from "./Window";

const mono = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';

export function PassageCard(props: { passage: Passage }) {
  return (
    <View
      style={{
        backgroundColor: tokens.paper,
        borderWidth: 1,
        borderColor: tokens.separator,
        borderRadius: 8,
        paddingHorizontal: 12,
        paddingVertical: 8,
        gap: 3,
      }}
    >
      <If when={props.passage.path}>
        {(path) => (
          <Text
            style={{
              fontFamily: mono,
              fontSize: 12.5,
              lineHeight: 18.75,
              color: tokens.inkLabel,
            }}
          >
            {path()}
          </Text>
        )}
      </If>
      <Text
        testID="passage-text"
        style={{
          fontFamily: tokens.sans,
          fontSize: 15.5,
          lineHeight: 26.35,
          color: tokens.inkSecondary,
          userSelect: "text",
        }}
      >
        {props.passage.text}
      </Text>
    </View>
  );
}
