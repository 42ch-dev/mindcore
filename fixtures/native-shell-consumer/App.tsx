// The entry the headless suite does not open: it exists so `nsh check` type-checks the app's own
// TSX against the declarations of the one nshm it depends on.
import { mount, Text, View } from "nsh";
import { MindcoreClient } from "mindcore";

/** The fixture's single screen; the lifecycle work runs in `mindcore.test.tsx`. */
function App() {
  return (
    <View style={{ flex: 1, alignItems: "center", justifyContent: "center" }}>
      <Text>{`mindcore native shell consumer: ${typeof MindcoreClient}`}</Text>
    </View>
  );
}

mount(() => <App />);
