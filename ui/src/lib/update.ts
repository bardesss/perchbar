// What the settings window says about updating Perchbar.

import type { UpdateView } from "../api";

export type UpdateAction = "install" | "notes" | "retry";

export interface UpdateLine {
  text: string;
  /** The buttons that go with the text. */
  actions: UpdateAction[];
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
      const percent = u.percent === null ? "" : `, ${u.percent}%`;
      return say(`Downloading ${u.version}${percent}`);
    }
    case "installing":
      return say(`Installing ${u.version}. Perchbar restarts by itself.`);
    case "error": {
      const text = u.message ?? "Something went wrong";
      return u.version ? say(text, "retry", "install", "notes") : say(text, "retry");
    }
  }
}
