# Privacy

Last changed: January 2, 2027

Perchbar collects nothing about you. It has no account, no ads, no tracking and no usage statistics, and it sends nothing to its maker.

## What goes over the internet

Perchbar itself contacts only GitHub, to look for a new version and to download it when you ask for that or have turned on automatic installing. Widgets contact websites to get what they show.

### Looking for a new version

- Perchbar asks GitHub (`github.com`) once a day for the newest version. GitHub passes that on to one of its download servers, such as `release-assets.githubusercontent.com`. If a check fails, Perchbar may try again an hour later.
- GitHub sees your IP address, which file Perchbar asks for (`latest.json`), and the name and version of the part that asks, `tauri-plugin-updater`. The request does not say which version of Perchbar you have, and it holds nothing about you, your PC or your widgets. What GitHub does with this is up to its own privacy policy.
- GitHub counts how often each file of a release is downloaded, and everyone can see that number, also the maker of Perchbar. It does not show who downloaded the file.
- To stop this, turn off **Check for updates daily** in the settings window. The button **Check for updates** there asks GitHub at any time, also when the daily check is off. **What's new** shows what came with that answer. If it came without notes, or the new version could not be installed, the **Release notes** button opens a page on GitHub in your browser.
- Perchbar downloads a new version after you choose **Install** (or **Try again**) in the settings window. If you turn on **Install updates automatically**, it also does so by itself: when nobody has used the PC for 10 minutes, or when Perchbar starts. That switch is off until you turn it on. While it is on, Perchbar asks Windows how long ago the mouse or keyboard was last used, not what was done with them, and keeps no record of that.
- Before each installation, Perchbar looks for the newest version once more. If it does not have it yet, it gets the installer from GitHub, the same way as above. GitHub sees your IP address and which installer it is, and so which version and which kind of processor it is for.
- The version from the Microsoft Store does none of this. The Store updates it.

### Widgets

- A widget can only contact the websites it lists. Perchbar shows that list and asks for your approval before a widget you add yourself can use them. The widgets that come with Perchbar are approved for you.
- A website that a widget contacts sees your IP address, the name and version of Perchbar, and what the widget asks for. A widget can also send what it knows: the settings you gave it, such as an API key for that website, what it remembered earlier, and your PC's time and time zone offset. What the website does with this is up to its own privacy policy.
- A widget can ask to see what is playing on your PC. Perchbar shows that before you approve it, for a widget you add yourself. Such a widget gets the title, artist, album, player, position and whether a player has a cover, for everything that tells Windows what it plays, such as Spotify and videos in a browser. It can send that to the websites it lists. It does not get the picture of the cover. It can pause, resume and skip, but only when you click one of its buttons.
- A widget can ask to see the battery of your Bluetooth devices. Perchbar shows that before you approve it, for a widget you add yourself. Such a widget gets the name, the kind (such as a mouse) and the battery level of each connected device, and can send that to the websites it lists. The name of a device can hold your own name. It does not get the address or serial number of a device, or devices that are not connected.
- A widget can ask to see how busy your PC is. Perchbar shows that before you approve it, for a widget you add yourself. Such a widget gets how busy the processor is, how much memory is in use, how busy the graphics and the disk are, how warm the graphics are and how fast data comes in and goes out, all in totals of now and of about the last minute, and can send that to the websites it lists. It does not get which programs or websites use them, or the name or address of your network.
- **Bitcoin Price** comes with Perchbar and is on from the first start. It asks Coinbase (`api.coinbase.com`) for the price of the coin and currency you picked, about once a minute. To stop this, switch the widget off or remove it in the settings window.
- **Weather** comes with Perchbar and does nothing until you switch it on and fill in a place. It sends the place you typed to Open-Meteo (`geocoding-api.open-meteo.com`) to find its coordinates, which it remembers. It sends the coordinates, rounded to about a kilometer, to `api.open-meteo.com` about every hour. [Open-Meteo says](https://open-meteo.com/en/terms) its logs can hold IP addresses and coordinates and are deleted after 90 days. To stop this, remove the widget.
- **Rain Soon** comes with Perchbar and does nothing until you switch it on and fill in a place. It sends the same things to Open-Meteo as **Weather**: the place you typed to `geocoding-api.open-meteo.com`, and the rounded coordinates to `api.open-meteo.com`, about every 5 minutes. To stop this, switch it off or remove it.
- **World Clock** also comes with Perchbar and contacts no websites.
- **Rotating Prices** comes with Perchbar and does nothing until you switch it on. About once a minute it asks Coinbase (`api.exchange.coinbase.com`) for the price of each coin in your list, in the currency you picked. If you enter your own API key for [Finnhub](https://finnhub.io), it sends that key and the US stocks in your list to `finnhub.io`. If you enter your own key for [Sparcero](https://sparcero.com), it sends that key and the European stocks in your list to `mapper.sparcero.com`, to look each one up, and to `mifid.sparcero.com` for the prices. With a key, these services can link the requests to your account. To stop this, remove the widget, or only the stocks or the key.
- **Now Playing** comes with Perchbar and does nothing until you switch it on. It asks Windows what is playing, contacts no websites and keeps nothing. To stop this, switch it off or remove it.
- **Device Battery** comes with Perchbar and does nothing until you switch it on. It asks Windows for the battery levels of your connected Bluetooth devices, contacts no websites and keeps nothing. To stop this, switch it off or remove it.
- **PC Load** comes with Perchbar and does nothing until you switch it on. It asks Windows how busy your PC is, contacts no websites and writes nothing to a file. To stop this, switch it off or remove it.
- **Countdown** comes with Perchbar and contacts no websites.

### With a proxy

Perchbar uses the proxy in the settings of Windows for widgets and for updates: one that you set by hand, or one that a setup script names. Whoever runs that proxy, for example your employer, can see:

- which hosts Perchbar contacts and when, such as `github.com` or `api.coinbase.com`, and how much data goes back and forth
- your IP address
- the name and version of the part that asks: Perchbar, or `tauri-plugin-updater` for updates. A SOCKS proxy does not get these.

If **Automatically detect settings** is on in Windows, as it is on many PCs, Perchbar asks Windows for the proxy and Windows looks on your network for a setup script. Whoever runs the network can offer one, and so send Perchbar through their proxy. Windows runs the script on your PC. It gets the names of the hosts that a widget may contact or that an update needs, but not which page is asked for. The computer that the script comes from sees your IP address.

The connection to the website stays encrypted, so the proxy cannot see which page is asked for, your API keys or the answer. This is different on a PC where the owner of the proxy has installed a certificate to look into encrypted connections, as some companies do. The website sees the IP address of the proxy instead of yours.

### Checking a website

Windows checks the certificate of every website that Perchbar or a widget contacts. To see whether a certificate was withdrawn, Windows can ask the organization that issued it. That organization then sees your IP address and can see which certificate it is about, and so which website. If the root certificate behind it is not on your PC yet, Windows gets that from Microsoft, which sees your IP address and which root certificate it is. Windows remembers the answers for a while, also for other programs.

The settings window uses Microsoft Edge WebView2, which is part of Windows 11. Microsoft may collect diagnostic data about it. See the [Microsoft privacy statement](https://www.microsoft.com/privacy/privacystatement) and the privacy settings in Windows.

You download Perchbar from a service such as GitHub or the Microsoft Store, which has its own privacy policy. If the installer finds no WebView2 on your PC, it downloads that from Microsoft. For apps from its Store, Microsoft can give the maker reports, such as how often the app was installed or crashed. Perchbar adds nothing to those reports.

## What stays on your PC

Perchbar keeps its files in `%APPDATA%\Perchbar`:

- your widgets, their settings and their order, and the settings of Perchbar itself
- what each widget remembers, such as the last prices
- when Perchbar last looked for a new version, what it found and the release notes of that version, the version it is installing, when a download last failed, how often automatic downloads of a version failed, why the last installation failed, and when it tried to install a version automatically, in `update.json`
- what you approved for each widget, in `approvals.json`, for which folder and whether it may see what is playing, the battery of your Bluetooth devices or how busy your PC is, in `approved-folders.json`, and the location of widget folders you added yourself
- API keys and other secrets that you enter in a secret field, encrypted by Windows for your account. Other settings, and what a widget remembers, are stored as plain text.
- a log with starts, new versions, errors and messages from widgets. It can hold folder names and website addresses. Perchbar replaces the secrets you entered with `[secret]`, but it cannot recognize one that is shorter than four characters or that a widget has changed first. The log stays small: at most two files of about 1 MB each.

Perchbar only asks Windows what is playing while a widget that is approved for it is on the taskbar. It keeps titles, artists, albums and covers in memory and writes none of them to its log or files. A widget can write them to its own log or remember them.

In the same way, Perchbar only asks Windows for Bluetooth devices while a widget that is approved for it is on the taskbar. It reads what Windows already knows and does not contact the devices. It keeps their names and levels in memory and writes none of them to its log or files. What you type under **Devices** in the settings of **Device Battery** is stored like any other setting.

Perchbar only asks Windows how busy your PC is while a widget that is approved for it is on the taskbar: the processor, the memory, the disk and the network speed, and the graphics and their temperature when a widget asks for them. To add up the graphics, it reads a figure for each running program, under the number that Windows gave that program and not its name, and passes on only the total. It keeps the totals of about the last minute in memory and writes none of them to its log or files. A widget can write them to its own log or remember them.

The settings window keeps its own data, such as a cache, in `%LOCALAPPDATA%\dev.perchbar.app`.

When a new version is installed, its installer and a temporary copy of Perchbar are put in your temp folder (`%TEMP%`). Perchbar deletes them when it starts and once more 10 minutes later. It leaves a folder alone if anything else is in it.

Perchbar can show a Windows notification with the version number when the daily check finds a new version that it will not install automatically, when automatic downloads of a version keep failing, after an update, and when it gives up on installing one automatically. Windows keeps notifications in its own list. A click on one opens a `perchbar://` link, which the installer registers in Windows and the uninstaller removes. Such a link can only open the settings window at the update or at What's new.

If **Start with Windows** is on, Windows also keeps an entry that starts Perchbar when you sign in.

## Removing everything

1. Uninstall Perchbar in **Settings > Apps > Installed apps** and tick **Delete the application data**. This deletes `%APPDATA%\Perchbar` and `%LOCALAPPDATA%\dev.perchbar.app`. Widget folders you added from elsewhere stay where they are.
2. Check that both folders are gone and delete what is left. You can paste each path into the address bar of File Explorer. They stay if you did not tick the box or if you use the portable exe, and version 0.3.0 and older always left the first one behind. With the portable exe, first turn off **Start with Windows**, quit Perchbar and delete the exe.
3. If you removed Perchbar soon after an update, an installer or a copy of Perchbar can still be in your temp folder. Paste `%TEMP%` into the address bar of File Explorer and delete the folders whose name starts with `perchbar-restart-`, and those called `Perchbar-`, a version number and `-updater-`.

## Questions

Ask them in a [GitHub issue](https://github.com/bardesss/perchbar/issues). Issues are public, so leave out anything private. If this page changes, its [history](https://github.com/bardesss/perchbar/commits/main/PRIVACY.md) shows what changed.
