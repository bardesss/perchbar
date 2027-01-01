// The permission review text (spec 5.4). Items come from a widget folder
// and are shown only through text bindings.

import type { Permissions, ReplacedView } from "../api";

export interface PermissionLine {
  lead: string;
  items: string[];
}

const MEDIA = "This widget can see what is playing on this PC, and control it when you click its buttons.";
const BATTERY = "This widget can see the names and battery levels of your connected Bluetooth devices.";
const LOAD =
  "This widget can see how busy this PC is: processor, memory, graphics, disk and network speed, and the temperature of the graphics. It cannot see which programs or websites.";

/**
 * What `added` lets a widget do, or one line saying there is no access.
 * `all` is everything the widget asks for, also what was approved before: a
 * website and something private are a risk together, whichever came first.
 */
export function permissionLines(added: Permissions, all: Permissions = added): PermissionLine[] {
  const lines: PermissionLine[] = [];
  if (added.network.length > 0) lines.push({ lead: "This widget will contact:", items: added.network });
  if (added.media) lines.push({ lead: MEDIA, items: [] });
  if (added.battery) lines.push({ lead: BATTERY, items: [] });
  if (added.load) lines.push({ lead: LOAD, items: [] });
  if (lines.length === 0) return [{ lead: "No network, file or data access", items: [] }];
  const seen: string[] = [];
  if (all.media) seen.push("what you play");
  if (all.battery) seen.push("the names and battery levels of your devices");
  if (all.load) seen.push("how busy this PC is");
  if (seen.length > 0 && all.network.length > 0) {
    const sends = `It could send ${seen.join(" and ")} to`;
    // Websites from an earlier review are not in the lines above.
    const unseen = (added.media || added.battery || added.load) && added.network.length < all.network.length;
    lines.push(unseen ? { lead: `${sends}:`, items: all.network } : { lead: `${sends} these websites.`, items: [] });
  }
  return lines;
}

/**
 * The line above a review of a blocked widget. A first review (nothing
 * approved before) has none: the permission lines say it all (spec 5.4).
 */
export function reviewIntro(name: string, firstReview: boolean): string | undefined {
  if (firstReview) return undefined;
  return `${name} now asks for more than you allowed. It stays off the taskbar until you allow:`;
}

/**
 * What installing over a missing widget carries over: a local widget whose
 * folder is missing, widgets left from one that is not loaded, or those of a
 * widget of Perchbar.
 */
export function replaceNotice(id: string, r: ReplacedView): string {
  const one = r.instances === 1;
  const keys = "The new widget also gets the saved API keys that it has a setting for";
  const what = r.secrets ? `settings. ${keys}` : "settings";
  const count = `${r.instances} ${one ? "copy" : "copies"}`;
  if (r.bundled !== null) {
    const head = `This takes the place of ${r.bundled} of Perchbar.`;
    if (r.instances === 0) return `${head} Remove widget on its page brings that one back.`;
    const kept = `${count} ${one ? "keeps its" : "keep their"} settings`;
    const lost = r.secrets ? `, but ${one ? "its" : "their"} saved API keys are deleted` : "";
    return `${head} ${kept}${lost}. Remove widget on its page removes ${one ? "it" : "them"} and brings the one of Perchbar back${r.secrets ? ", without the keys" : ""}.`;
  }
  if (r.folder === null) {
    return `Perchbar still has ${count} of an earlier ${id}. This folder takes ${one ? "it" : "them"} over, and ${one ? "it keeps its" : "they keep their"} ${what}.`;
  }
  const head = `This replaces ${id}, whose folder is missing (${r.folder}).`;
  if (r.instances === 0) return head;
  return `${head} Its ${count} ${one ? "keeps its" : "keep their"} ${what}.`;
}
