# Privacy

Last changed: December 30, 2026

Perchbar collects nothing about you. It has no account, no ads, no tracking and no usage statistics, and it sends nothing to its maker.

## What goes over the internet

Perchbar itself contacts no websites. Widgets do, to get what they show.

- A widget can only contact the websites it lists. Perchbar shows that list and asks for your approval before a widget you add yourself can use them. The widgets that come with Perchbar are approved for you.
- A website that a widget contacts sees your IP address, the name and version of Perchbar, and what the widget asks for. A widget can also send what it knows: the settings you gave it, such as an API key for that website, what it remembered earlier, and your PC's time and time zone offset. What the website does with this is up to its own privacy policy.
- **Bitcoin Price** comes with Perchbar and is on from the first start. It asks Coinbase (`api.coinbase.com`) for the price of the coin and currency you picked, about once a minute. To stop this, remove the widget from your taskbar in the settings window.
- **World Clock** also comes with Perchbar and contacts no websites.

The settings window uses Microsoft Edge WebView2, which is part of Windows 11. Microsoft may collect diagnostic data about it. See the [Microsoft privacy statement](https://www.microsoft.com/privacy/privacystatement) and the privacy settings in Windows.

You download Perchbar from a service such as GitHub or the Microsoft Store, which has its own privacy policy. If the installer finds no WebView2 on your PC, it downloads that from Microsoft. For apps from its Store, Microsoft can give the maker reports, such as how often the app was installed or crashed. Perchbar adds nothing to those reports.

## What stays on your PC

Perchbar keeps its files in `%APPDATA%\Perchbar`:

- your widgets, their settings and their order, and the settings of Perchbar itself
- what each widget remembers, such as the last prices
- what you approved for each widget, and the location of widget folders you added yourself
- API keys and other secrets that you enter in a secret field, encrypted by Windows for your account. Other settings, and what a widget remembers, are stored as plain text.
- a log with starts, errors and messages from widgets. It can hold folder names and website addresses. Perchbar replaces the secrets you entered with `[secret]`, but it cannot recognize one that is shorter than four characters or that a widget has changed first. The log stays small: at most two files of about 1 MB each.

The settings window keeps its own data, such as a cache, in `%LOCALAPPDATA%\dev.perchbar.app`.

If **Start with Windows** is on, Windows also keeps an entry that starts Perchbar when you sign in.

## Removing everything

1. Uninstall Perchbar in **Settings > Apps > Installed apps** and tick **Delete the application data**. This deletes `%APPDATA%\Perchbar` and `%LOCALAPPDATA%\dev.perchbar.app`. Widget folders you added from elsewhere stay where they are.
2. Check that both folders are gone and delete what is left. You can paste each path into the address bar of File Explorer. They stay if you did not tick the box or if you use the portable exe, and version 0.3.0 and older always left the first one behind. With the portable exe, first turn off **Start with Windows**, quit Perchbar and delete the exe.

## Questions

Ask them in a [GitHub issue](https://github.com/bardesss/perchbar/issues). Issues are public, so leave out anything private. If this page changes, its [history](https://github.com/bardesss/perchbar/commits/main/PRIVACY.md) shows what changed.
