// Rotating Prices: coins from Coinbase Exchange, US stocks from Finnhub and
// European stocks from Sparcero, one frame each. One item that fails never
// hides the others.
const MAX_ITEMS = 12;
// "ASML.AS" is Amsterdam. The code of an exchange works too: "ENEL.XMIL".
const EXCHANGES = { AS: "XAMS", BR: "XBRU", PA: "XPAR", DE: "XETR", L: "XLON" };

const clean = (list) => [...new Set((list ?? []).map((s) => s.trim().toUpperCase()).filter(Boolean))];
const warning = (text, tooltip) =>
  ({ blocks: [{ type: "text", value: text }, { type: "icon", name: "warning", color: "warn" }], tooltip });
// An error that trying again will not solve, such as a wrong ticker.
const problem = (message) => Object.assign(new Error(message), { final: true });

// Like format.money, with three digits that count below 1, such as €0.00000285.
function money(value, currency, exact) {
  if (value >= 1 && !exact) return format.money(value, currency);
  const decimals = value >= 1 ? 2 : Math.min(12, 2 - Math.floor(Math.log10(value)));
  return format.money(0, currency).replace("0.00", format.number(value, decimals));
}

async function get(service, url, headers = {}) {
  const res = await fetch(url, { headers });
  if (res.status === 401) throw problem(`${service} does not accept the API key. Check it in the settings`);
  if (res.status === 403) throw problem(`${service} does not offer this with your plan`);
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`${service} returned HTTP ${res.status}`);
  return await res.json();
}

// Each of these gives { price, from, currency }; the color compares with "from".
async function coin(symbol, currency) {
  const pair = encodeURIComponent(`${symbol}-${currency}`);
  const data = await get("Coinbase", `https://api.exchange.coinbase.com/products/${pair}/stats`);
  if (!(data?.last > 0)) throw problem(`Coinbase has no price for ${symbol} in ${currency}`);
  return { price: Number(data.last), from: Number(data.open), currency };
}

async function usStock(symbol, key) {
  const url = `https://finnhub.io/api/v1/quote?symbol=${encodeURIComponent(symbol)}`;
  const data = await get("Finnhub", url, { "X-Finnhub-Token": key });
  // Finnhub answers an unknown stock with zeros.
  if (!(data?.c > 0)) throw problem(`Finnhub has no US stock ${symbol}`);
  return { price: data.c, from: data.pc, currency: "USD" };
}

// Sparcero knows stocks by ISIN: each is looked up once and kept in "isins".
// The prices of all stocks come in one request.
function euStocks(stocks, key, isins) {
  const headers = { Authorization: `Bearer ${key}` };
  const lookups = stocks.map(async ({ symbol, ticker, mic }) => {
    if (isins[symbol]) return isins[symbol];
    const url = `https://mapper.sparcero.com/api/1.0/ticker/${encodeURIComponent(ticker)}?mic=${mic}`;
    const found = (await get("Sparcero", url, headers))?.isins ?? [];
    if (found.length !== 1) throw problem(`Sparcero knows ${found.length || "no"} stocks called ${ticker} on ${mic}`);
    return (isins[symbol] = found[0]);
  });
  const prices = Promise.allSettled(lookups).then((all) => {
    const pairs = all.flatMap((r, i) => (r.value ? [`${stocks[i].mic}:${r.value}`] : []));
    const url = `https://mifid.sparcero.com/api/1.0/cgi/last-prices-pc/?pairs=${pairs.join(",")}`;
    return pairs.length ? get("Sparcero", url, headers) : null;
  });
  return stocks.map(async ({ symbol, mic }, i) => {
    const isin = await lookups[i];
    const [currency, last] = Object.entries((await prices)?.[isin]?.[mic] ?? {})[0] ?? [];
    if (!(last?.p > 0)) throw new Error(`Sparcero has no trade of ${symbol} in the last days`);
    return { price: last.p, from: last.pcp, currency };
  });
}

export default async function update({ settings, storage, time }) {
  const [usKey, euKey] = [settings.finnhubKey, settings.sparceroKey].map((k) => (k ?? "").trim());
  const currency = settings.currency ?? "USD";
  const stocks = clean(settings.stocks).map((symbol) => {
    const [, ticker, end] = symbol.match(/^(.+)\.([A-Z0-9]+)$/) ?? [];
    return { symbol, ticker, mic: EXCHANGES[end] ?? (end?.length === 4 ? end : null) };
  });
  const all = clean(settings.coins).map((symbol) => ({ symbol, id: `coin ${symbol} ${currency}` }))
    .concat(stocks.filter((s) => (s.mic ? euKey : usKey)).map((s) => ({ ...s, id: `stock ${s.symbol}`, stock: true })));
  const items = all.slice(0, MAX_ITEMS);

  const isins = storage.get("isins") ?? {};
  const european = items.filter((i) => i.mic);
  const eu = euStocks(european, euKey, isins);
  const results = await Promise.all(items.map((i) =>
    (i.mic ? eu[european.indexOf(i)] : i.stock ? usStock(i.symbol, usKey) : coin(i.symbol, currency))
      .catch((e) => ({ error: e.message, final: e.final }))));
  storage.set("isins", Object.fromEntries(european.filter((i) => isins[i.symbol]).map((i) => [i.symbol, isins[i.symbol]])));
  // Nothing new and a service out of reach: Perchbar keeps the old prices.
  const failed = results.find((r) => r.error && !r.final);
  if (failed && !results.some((r) => r.price)) throw new Error(failed.error);

  const [now, old, saved] = [time.now(), storage.get("prices") ?? {}, {}];
  const frames = items.map(({ symbol, id, stock, mic }, i) => {
    const { error, final, ...fresh } = results[i];
    const last = error ? old[id] : { ...fresh, at: `${now.weekday} ${now.hhmm}` };
    if (final || !last) return warning(symbol, error);
    saved[id] = last;
    const change = last.from > 0 ? Math.round((last.price / last.from - 1) * 1000) / 10 : 0;
    const color = error ? "muted" : change > 0 ? "up" : change < 0 ? "down" : "default";
    const percent = `${change > 0 ? "+" : ""}${format.number(change, 1)}%`;
    return {
      blocks: [{ type: "text", value: symbol }, { type: "text", value: money(last.price, last.currency), color },
        { type: "text", value: percent, size: "small", color }],
      tooltip: `${symbol} ${money(last.price, last.currency, true)} · ${percent} ${stock ? "since the previous close" : "in 24 hours"}\n` +
        (error ? `Not updated since ${last.at}: ${error}` : `Updated ${now.hhmm}`) +
        (mic ? "\nAbout 15 minutes delayed · Data by Sparcero" : ""),
    };
  });
  storage.set("prices", saved);

  const keyNeeded = (what, site) => warning(what, `${what} need a free API key from ${site}. Add it in the settings`);
  if (!usKey && stocks.some((s) => !s.mic)) frames.push(keyNeeded("US stocks", "finnhub.io"));
  if (!euKey && stocks.some((s) => s.mic)) frames.push(keyNeeded("EU stocks", "sparcero.com"));
  if (!frames.length) return warning("Prices", "Add a coin or a stock in the settings");
  if (all.length > MAX_ITEMS) frames.forEach((f) => { f.tooltip += `\nOnly the first ${MAX_ITEMS} of ${all.length} are shown`; });
  return { frames, rotate: Math.min(3600, Math.max(2, Math.round(Number(settings.rotate) || 6))) };
}
