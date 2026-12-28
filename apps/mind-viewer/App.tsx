import { mount } from "nsh";
import process from "process";
import { MindWindow } from "./src/MindWindow";
import { pickFolder, pickZip } from "./src/intake/preview";
import { createSession, hostAuthorityRoot } from "./src/state/minds";
import { createWindowHost } from "./src/state/windowFlow";

const authorityRoot = hostAuthorityRoot();
const useClient = createSession(authorityRoot);
const host = createWindowHost({
  cwd: process.dataDir ?? "",
  pick: (source, identify) => source === "folder" ? pickFolder(identify) : pickZip(identify),
});
mount(() => <MindWindow useClient={useClient} host={host} />);
