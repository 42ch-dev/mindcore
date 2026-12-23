import { mount } from "nsh";
import process from "process";
import { MindWindow } from "./src/MindWindow";
import { readDestination } from "./src/analysis/destination";
import { pickFolder, pickZip } from "./src/intake/preview";
import { startHubHost } from "./src/reasoning/hub";
import { createSession, hostAuthorityRoot } from "./src/state/minds";
import type { WindowHost } from "./src/state/windowFlow";

const useClient = createSession(hostAuthorityRoot());
const dataDir = process.dataDir ?? "";
const host: WindowHost = {
  pick: (source, identify) => source === "folder" ? pickFolder(identify) : pickZip(identify),
  discover: () => readDestination({ cwd: dataDir }),
  start: (destination) => startHubHost({ cwd: dataDir, destination }),
};
mount(() => <MindWindow useClient={useClient} host={host} />);
