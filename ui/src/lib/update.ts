// What the settings window says about updating Perchbar.

import type { UpdateView } from "../api";

export type UpdateAction = "install" | "notes" | "retry";

export interface UpdateLine {
  text: string;
  /** The buttons that go with the text. */
  actions: UpdateAction[];
  /** How far along it is. Changes often, so not for a live region. */
  progress?: string;
}

export function updateLine(u: UpdateView): UpdateLine {
  const say = (text: string, ...actions: UpdateAction[]): UpdateLine => ({ text, actions });
  switch (u.phase) {
    case "idle":
      return say("");
    case "checking":
      return say("Checking...");
    case "latest":
      return say("You have the latest version.");
    case "available":
      return say(`Version ${u.version} is available.`, "install", "notes");
    case "downloading": {
      const progress = u.percent === null ? undefined : `${u.percent}%`;
      return { ...say(`Downloading ${u.version}`), progress };
    }
    case "installing":
      return say(`Installing ${u.version}. Perchbar restarts by itself.`);
    case "error": {
      const text = u.message ?? "Something went wrong";
      // Without a version there is nothing to install: "Check for updates",
      // which is always there, tries again.
      if (!u.version) return say(text);
      return say(text, u.failed === "check" ? "install" : "retry", "notes");
    }
  }
}
