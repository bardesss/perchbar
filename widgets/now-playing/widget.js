// Now Playing: the song in Spotify or any other player, with its cover,
// progress and buttons. Perchbar runs it again when the song changes.
const WIDTH = 90;
const COMMANDS = { previous: "previous", toggle: "playPause", next: "next" };

const unit = (n) => Math.min(1, Math.max(0, n));

// A player that has stopped without a song has nothing to show.
const isEmpty = (s) => s.status === "stopped" && !s.title;

function choose(sessions, anyPlayer) {
  if (anyPlayer) {
    return sessions.find((s) => s.status === "playing") ?? sessions.find((s) => !isEmpty(s));
  }
  return sessions.find((s) => s.app.toLowerCase().includes("spotify"));
}

// One line of text, above the bar when there is one.
function line(value, player, settings) {
  const { position, duration } = player;
  const playing = player.status === "playing";
  const text = { type: "text", value, width: WIDTH, scroll: settings.scroll && playing };
  if (!settings.progress || !(duration > 0)) return text;
  return {
    type: "stack",
    top: { ...text, size: "small" },
    bottom: {
      type: "bar",
      value: unit(position / duration),
      perSecond: playing ? unit(1 / duration) : 0,
      width: WIDTH,
    },
  };
}

function controls({ status, canPrevious, canPlayPause, canNext }) {
  const playing = status === "playing";
  return [
    { type: "icon", name: "previous", action: "previous", label: "Previous", disabled: !canPrevious },
    {
      type: "icon",
      name: playing ? "pause" : "play",
      action: "toggle",
      label: playing ? "Pause" : "Play",
      disabled: !canPlayPause,
    },
    { type: "icon", name: "next", action: "next", label: "Next", disabled: !canNext },
  ];
}

export default async function update({ settings, media, action }) {
  const anyPlayer = settings.player === "Any player";
  const player = choose(media.sessions(), anyPlayer);

  // The widget runs again once the player has changed, so this run does not
  // have to show the result of the click.
  const command = COMMANDS[action];
  if (player && command && !(await media[command](player.id))) {
    console.warn(`The player did not take "${action}"`);
  }

  if (!player || isEmpty(player)) {
    const tooltip = anyPlayer ? "Nothing is playing" : "Spotify is not playing";
    if (settings.hide) return { hide: tooltip };
    return { blocks: [{ type: "icon", name: "music", color: "muted" }], tooltip };
  }

  const { title, artist, album, appName } = player;
  const name = title || appName;
  // The title and the artist take turns. Without a name there is no song.
  const names = !name ? [] : artist && artist !== name ? [name, artist] : [name];
  const before = settings.cover ? [{ type: "image", src: player.cover }] : [];
  const after = settings.controls ? controls(player) : [];
  const lines = settings.song ? names.map((n) => [line(n, player, settings)]) : [];

  const tooltip = [title, artist, album, appName].filter(Boolean).join(" · ");
  const frames = (lines.length ? lines : [[]]).map((song) => {
    const blocks = [...before, ...song, ...after];
    return { blocks: blocks.length ? blocks : [{ type: "icon", name: "music" }], tooltip };
  });
  // A new song starts with its title. Spread, so no character is cut in half.
  return { frames, rotate: 6, key: [...names.join("\n")].slice(0, 300).join("") };
}
