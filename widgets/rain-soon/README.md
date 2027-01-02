# Rain Soon

Tells when rain or snow starts or stops in a place you choose, such as `in 45 min` or `stops in 30 min`, refreshed every 5 minutes. `for 2+ h` means that it does not stop within the time you chose. The tooltip has the amount.

Settings: `place`, a city or place in English such as `Munich` or `Paris, Texas`. `ahead` is how far it looks: 1, 2 or 4 hours. `hide` takes the widget off the taskbar while no rain or snow is coming.

This is a forecast in steps of 15 minutes, not a radar picture, so a short shower can be missed or come at another time. Only parts of Central Europe and North America have a real forecast per 15 minutes; elsewhere it is worked out from hourly values. Less than 0.1 mm in 15 minutes counts as dry.

Data: [Weather data by Open-Meteo.com](https://open-meteo.com/), licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), combined and rounded for display. Place search based on [GeoNames](https://www.geonames.org).
The place you type goes to `geocoding-api.open-meteo.com` and its coordinates to `api.open-meteo.com`. No account or key is needed; the free service is for non-commercial use.
