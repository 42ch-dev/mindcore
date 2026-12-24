import { mount } from "nsh";
import process from "process";
import { MindWindow } from "./src/MindWindow";
import { pickFolder, pickZip } from "./src/intake/preview";
import { createSession, hostAuthorityRoot } from "./src/state/minds";
import { createWindowHost } from "./src/state/windowFlow";

const useClient = createSession(hostAuthorityRoot());
const host = createWindowHost({
  cwd: process.dataDir ?? "",
  pick: (source, identify) => source === "folder" ? pickFolder(identify) : pickZip(identify),
});
mount(() => <MindWindow useClient={useClient} host={host} />);
