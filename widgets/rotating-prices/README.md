# Rotating Prices

Shows coins and stocks one after the other, refreshed every minute. The color and percentage compare a coin with 24 hours ago and a stock with its previous close.

Settings: `coins` (such as `BTC`) and their `currency`; `stocks`, such as `AAPL` for the US, `ASML.AS` for Amsterdam, `.BR` Brussels, `.PA` Paris, `.DE` Xetra, `.L` London, or an exchange code as in `ENEL.XMIL`; `finnhubKey` for US stocks, `sparceroKey` for European ones; and `rotate` (seconds per price). At most 12 coins and stocks together.

Data: coins from Coinbase Exchange, without a key. US stocks from [Finnhub](https://finnhub.io), with your own free key; the free plan is for personal use. European stocks: data by [Sparcero](https://sparcero.com), with your own free key, about 15 minutes delayed.
Hosts: `api.exchange.coinbase.com`, `finnhub.io`, `mapper.sparcero.com` and `mifid.sparcero.com`. Each key goes only to its own service, never in a web address.
