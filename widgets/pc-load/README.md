# PC Load

Shows how busy this PC is: the processor and the memory, each with a bar, and how fast data comes in and goes out. You can add the graphics, their temperature and the disk, and see lines of the last minute instead of bars. The color changes at a percentage you choose.

Settings: `processor`, `memory`, `graphics`, `temperature`, `disk` and `network` choose what it shows. `unit` is Mbps or MB/s for the network, and `degrees` is °C or °F. `style` shows bars, or lines from 0 to 100%. `warn` is the percentage from which the color changes. In a group that takes turns, a line starts again when the widget was away for 15 seconds.

With more than one graphics chip or disk, it shows the busiest, and the temperature of the warmest chip. For graphics that is the busiest part of the chip, as in Task Manager, and for a disk the part of the time that it worked. Not every graphics chip tells its temperature: then there is a dash.

Data: Windows gives the totals, every 2 seconds while the widget is on the taskbar, but not while the taskbar is hidden or behind a full-screen app, the PC is locked or the screen is off. The network speed is that of all Wi-Fi and cable connections together, so copying a file to another PC at home counts too. The widget does not know which programs or websites use them and contacts no websites. Perchbar keeps the last minute in memory and never in a file.
