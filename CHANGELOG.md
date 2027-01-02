# Changelog

What changed for people who use Perchbar, newest version first. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- A **Rain Soon** widget, under **Available widgets**: when rain or snow starts or stops in a place you choose, such as "in 45 min". It looks 1, 2 or 4 hours ahead and can hide while none is coming. It is a forecast in steps of 15 minutes, not a radar picture. Weather data by [Open-Meteo.com](https://open-meteo.com/).
- Pick a device in the settings of **Device Battery**: your connected devices are under the list, and a click adds one. You can still type a name, for example of a device that is off.
- For people who make widgets: a list in the settings can suggest the connected Bluetooth devices. See [Let people pick a device](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#let-people-pick-a-device).
- A **Countdown** widget, under **Available widgets**: how many days are left until a date you choose. It can repeat every year, for a birthday, and leave the taskbar once the date has passed.
- For people who make widgets: a setting can be a date, which people pick from a calendar. See [Settings](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#settings).

## [0.7.0] - 2027-01-01

### Added

- A **PC Load** widget, under **Available widgets**: how busy your processor and memory are and how fast your network is, every 2 seconds. You can add your graphics, their temperature and your disk, see lines of the last minute instead of bars, and choose Mbps or MB/s. The color changes at 90%, or at the percentage you set. It rests while the taskbar is hidden or behind a full-screen app, the PC is locked or the screen is off.
- For people who make widgets: a widget can ask to see how busy the PC is, and then run every 2 seconds. A `spark` can have a fixed scale and its own width. See [The load of the PC](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#the-load-of-the-pc).
- A **Device Battery** widget, under **Available widgets**: the battery of your connected Bluetooth headset, mouse, keyboard or controller. Show all of them or choose some, side by side or in turn. The color warns at 20%, or at the percentage you set. Only devices that tell Windows their level are in it.
- For people who make widgets: a widget can ask to see the names and battery levels of connected Bluetooth devices, and there are icons for a headset, mouse, keyboard and controller. See [Bluetooth batteries](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#bluetooth-batteries).
- **Hide when nothing is playing**, a setting of **Now Playing**: the widget leaves the taskbar when there is no song, and comes back when a player starts. A paused song stays. It is off until you turn it on. The settings window says why the widget is hidden.
- **Show dots under rotating widgets**, a switch in the settings of Perchbar itself: turn it off to hide the small dots under every widget and group that takes turns. Rotating, scrolling and clicking work the same without them. The dots stay until you turn them off.
- For people who make widgets: a widget that has nothing to show can leave the taskbar for a while. See [Nothing to show](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#nothing-to-show).

### Changed

- An update now also brings the new version of the widgets of Perchbar that you already have, such as **Now Playing**. Your settings and places stay. A widget stays as it is when you changed its `widget.json` or `widget.js`, and files that you added or a README that you changed stay too.

### Fixed

- When your own widget takes the place of a widget of Perchbar, an API key that Perchbar could not store encrypted is now deleted too, and the question before it says so.
- Programs that uninstall other programs, such as winget, can now remove Perchbar without opening its uninstall window. Your widgets and settings stay. Before, `winget uninstall` said that Perchbar was uninstalled while that window still waited for a click.
- An open tooltip moves along with its widget when the widgets move on the taskbar, for example when you change **Extra space at the edge** or when another app puts a widget there.

## [0.6.0] - 2027-01-01

### Added

- A **Now Playing** widget, under **Available widgets**: the song in Spotify or any other player, with its cover, its progress and buttons for previous, play or pause, and next. In its settings you choose the player and what it shows.
- Widgets and updates use the proxy that is set in Windows: by hand, with a setup script or with automatic detection. A SOCKS proxy of version 4a works too.
- For people who make widgets: bars that move by themselves, text with a fixed width that can slide past, icons for play, pause, next and previous, and a `key` that starts the frames again. See [Making your own widget](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#moving-bars-and-long-text).
- For people who make widgets: buttons. A click on a text or icon runs the widget with the `action` of that button. See [Buttons](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#buttons).
- For people who make widgets: a widget can ask to see what is playing on the PC, show the cover, and pause or skip when someone clicks its buttons. See [What is playing](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md#what-is-playing).

### Changed

- **Load from folder...** lets your own widget take the place of a widget of Perchbar with the same `id`. It asks first, and the places and settings on your taskbar stay. API keys that you saved for the one of Perchbar are deleted, and the question says so. **Remove widget** brings the one of Perchbar back.
- The settings window shows every widget in one of two lists: **On your taskbar** or **Available widgets**. The switch moves a widget between them and its settings stay. A widget that you switch on goes to the end of the taskbar.
- The settings of Perchbar itself are on their own page, behind **Settings** at the bottom left. A dot there means that there is a new version.
- **Load from folder...** is always at the bottom of the lists and opens the folder picker right away.
- **Add another** on the page of a widget puts a second copy on the taskbar.
- A widget that you switch off or hide leaves its rotation group.

### Fixed

- Your own widget from **Load from folder...** stays when a new version of Perchbar brings a widget with the same `id`. Before, the one of Perchbar took its place on the taskbar without a word. The settings window now tells you that there are two, and how to use the other one.
- A widget folder that you copy by hand into the `widgets` folder waits for **Allow** before it can use the network, also when you allowed another folder with the same `id` before. What you allowed in an older version stays.
- The question before **Remove widget** names the widget that you get in its place, if there is one. When Perchbar cannot save your taskbar, it does not remove the widget.
- When the list of the widgets that you loaded from a folder (`local.json`) is damaged, it stays where it is, and the settings window tells you where the file is and how to get your widgets back. Before, Perchbar forgot those widgets.
- A widget works with a website whose root certificate Windows has not downloaded yet. Before, it failed with "UnknownIssuer" in the log until another program had opened a website with the same root.
- A click between the characters of "+N" opens the list too. All of a widget now reacts to the mouse as well, not only its text and icons.
- With a high contrast theme of Windows, the settings window shows which widget or page is selected, and no longer draws double lines between the widgets.
- With a screen reader or the keyboard, you keep your place in the settings window while Perchbar checks for updates, and after you remove, allow or reload a widget. Messages such as **Saved** are read out, and so is the new place of a widget that you move. A switch that cannot be used tells why.
- The review of a widget folder starts at its title and no longer at **Install**, so pressing Enter right away does not install the widget.
- The settings window stays in order when you change the text size in Windows while it is open. Before, the bottom of the page could fall outside the window.
- The installer waits until Windows has let go of a Perchbar that was just closed. The uninstaller of 0.5.0 and older does not. If you choose **Uninstall before installing** and see "Insufficient permissions to close Perchbar", wait a moment and try again.
- Colored buttons that cannot be used yet, such as **Save** beside an empty key, look that way.
- Bars, rings and other parts of a widget in your Windows accent color are easier to see. With a dark taskbar they use the lighter shade that Windows makes of that color. With a light taskbar they use a darker shade if the color is light, as the default blue is. If Windows gives the frames of windows another accent color than apps, widgets now follow the one of apps. A color that a widget picks itself stays the same.

## [0.5.0] - 2026-12-31

### Added

- A **Weather** widget, under **Add widget**: the temperature and conditions now in a place you choose, refreshed every hour. Weather data by [Open-Meteo.com](https://open-meteo.com/).
- A **Rotating Prices** widget, also under **Add widget**: coins and stocks take turns in one spot, each with its price and change. Coins work right away. US stocks need your own free key from [Finnhub](https://finnhub.io/), European stocks your own free key from [Sparcero](https://sparcero.com/).

### Changed

- When you approve a widget, Perchbar no longer mentions files or data sources. Widgets never had access to those. Widgets that still ask for them keep working.
- A widget that fails no longer tries again sooner than its normal refresh, unless there was no internet connection.
- When a widget reports a problem, Perchbar shows only the widget's message. The technical details are in the log.

### Fixed

- Clicking a Perchbar notification in the Windows notification centre now opens the right settings. Before, nothing happened.
- A widget that uses too much memory now always says so.

## [0.4.0] - 2026-12-30

### Added

- Perchbar asks GitHub once a day whether there is a new version and shows it in the right-click menu and the settings window. You can turn this off with **Check for updates daily**.
- A Windows notification when the daily check finds a new version, once per version. For a version that Perchbar will install automatically, it only comes after the download has failed three times.
- A **Check for updates** button in the settings window.
- **What's new** in the settings window: the changes in each version, and those of a new version before you install it.
- **Install** in the settings window downloads and installs a new version. Perchbar restarts by itself; if the installation fails, your old version comes back and the settings window says so.
- **Install updates automatically** in the settings window installs a new version when nobody has used the PC for 10 minutes, or the next time Perchbar starts. It is off until you turn it on.
- A Windows notification after an update. Click it to see what is new.
- A [guide for making your own widgets](https://github.com/bardesss/perchbar/blob/main/docs/making-widgets.md), with or without an AI assistant.

### Changed

- A new icon: a bird that perches on a bar.
- The **Perchbar** settings are grouped and in a new order, with **Open log folder** and **Quit Perchbar** at the bottom.

### Removed

- The portable exe. Quit Perchbar, run the installer once and delete the portable exe. Your widgets and settings stay.

### Fixed

- The uninstaller now deletes your widgets, settings and secrets when you tick **Delete the application data**. Before, it left them behind.
- **Position on the taskbar** no longer jumps back for a moment when you pick twice quickly.

## [0.3.0] - 2026-12-30

### Added

- Perchbar for ARM64, as an installer and a portable exe.
- A setting to put the widgets on the left side of the taskbar instead of next to the tray.
- Support for a taskbar on the left or right edge of the screen. The widgets are stacked there.
- A setting for extra space at the edge.
- A **Quit Perchbar** button in the settings window.

### Changed

- Starting Perchbar while it is already running opens the settings window.

### Fixed

- Perchbar no longer covers the taskbar widgets of other apps. It looks for a free spot and moves along when those widgets change ([#22](https://github.com/bardesss/perchbar/issues/22)).
- Tooltips are centered on their widget and stay on the screen.

## [0.2.0] - 2026-11-14

### Added

- Widgets on the Windows 11 taskbar that follow the theme and the display scaling. What does not fit folds into "+N".
- Two widgets: Bitcoin price and World clock.
- A settings window to add, configure, reorder, group and hide widgets.
- Your own widgets, each running in a sandbox that only reaches the websites it declares.
- Start with Windows.

[0.7.0]: https://github.com/bardesss/perchbar/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/bardesss/perchbar/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/bardesss/perchbar/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/bardesss/perchbar/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/bardesss/perchbar/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/bardesss/perchbar/releases/tag/v0.2.0
