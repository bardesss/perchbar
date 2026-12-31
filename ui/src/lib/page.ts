/** What the main pane shows. */
export type Page =
  /** An instance or a group. */
  | { kind: "item"; id: string }
  /** An installed widget without copies. */
  | { kind: "widget"; id: string }
  /** A local widget without copies whose folder is missing. */
  | { kind: "missing"; id: string }
  | { kind: "settings" }
  | { kind: "news" };
