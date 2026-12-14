import { mount } from "nsh";
import process from "process";
import { MindWindow } from "./src/MindWindow";
import { digestOf } from "./src/analysis/consent";
import { readDestination } from "./src/analysis/destination";
import { pickFolder, pickZip } from "./src/intake/preview";
import { startOmpHost } from "./src/reasoning/process";
import { createSession, hostAuthorityRoot } from "./src/state/minds";
import type { WindowHost } from "./src/state/windowFlow";

const useClient = createSession(hostAuthorityRoot());
const host: WindowHost = {
  pick: (source, identify) => source === "folder" ? pickFolder(identify) : pickZip(identify),
  discover: () => readDestination({ dataDir: process.dataDir ?? "" }),
  start: (consent, runId) => startOmpHost({
    dataDir: process.dataDir ? `${process.dataDir}/analysis/${digestOf([runId])}` : "",
    consent,
  }),
};
mount(() => <MindWindow useClient={useClient} host={host} />);
