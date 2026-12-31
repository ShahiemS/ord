(() => {
  const article = document.querySelector('article[data-track-view="article"]');
  const toc = article?.querySelector('.ad-toc');
  if (toc) {
    // Older versions of Ord do not supply is_current to template loops.
    article.querySelectorAll('aside a[data-entry]').forEach(link => {
      if (link.dataset.entry === article.dataset.slug) link.remove();
    });
    const list = toc.querySelector('ol');
    const headings = [...article.querySelectorAll('.ad-copy h2, .ad-copy h3, .ad-copy h4')];
    const mainLevel = Math.min(...headings.map(h => Number(h.tagName[1])));
    for (const h of headings) {
      const title = h.textContent.trim().replace(/\s+/g, ' ');
      if (!title) continue;
      if (!h.id || document.getElementById(h.id) !== h) {
        const base = title.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '')
          .replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'onderdeel';
        let id = base;
        for (let i = 2; document.getElementById(id); i++) id = base + '-' + i;
        h.id = id;
      }
      const li = document.createElement('li');
      if (Number(h.tagName[1]) > mainLevel) li.className = 'ad-subheading';
      const link = document.createElement('a');
      link.href = '#' + encodeURIComponent(h.id);
      link.textContent = title;
      li.append(link);
      list.append(li);
    }
    toc.hidden = !list.childElementCount;
  }
})();

// Keep the cards in sync across opening time, closing time and midnight,
// even when a visitor leaves a page open or returns to a cached page.
(() => {
  const cards = [...document.querySelectorAll('.ad-hours-status')];
  if (!cards.length) return;
  const clock = new Intl.DateTimeFormat('nl-NL', {
    timeZone: 'Europe/Amsterdam', weekday: 'long', hour: '2-digit', minute: '2-digit', hourCycle: 'h23'
  });
  const days = ['maandag','dinsdag','woensdag','donderdag','vrijdag','zaterdag','zondag'];
  function schedule(raw) {
    if (/^(24\/7|altijd open)$/i.test(raw.trim())) return Array(7).fill('24 uur geopend');
    const week = [];
    for (const line of raw.split(/[;\n]/)) {
      const match = line.trim().match(/^([a-z]+)\s*:\s*(.+)$/i);
      if (match) week[days.indexOf(match[1].toLowerCase())] = match[2].trim();
    }
    return week;
  }
  function spans(text) {
    const times = [];
    for (const match of text.matchAll(/\b(\d{1,2})(?:[:.](\d\d))?\s*[-–—]\s*(\d{1,2})(?:[:.](\d\d))?\b/g)) {
      const [, h, m = '0', hh, mm = '0'] = match;
      if (+h < 24 && +m < 60 && +mm < 60 && (+hh < 24 || (+hh === 24 && +mm === 0))) {
        times.push([60 * h + +m, 60 * hh + +mm]);
      }
    }
    return times;
  }
  const schedules = cards.map(el => schedule(el.dataset.hours));
  function refresh() {
    const now = Object.fromEntries(clock.formatToParts(new Date()).map(p => [p.type, p.value]));
    const day = days.indexOf(now.weekday.toLowerCase());
    const time = 60 * now.hour + +now.minute;
    cards.forEach((card, i) => {
      const today = schedules[i][day] || '';
      const yesterday = schedules[i][(day + 6) % 7] || '';
      const overnight = spans(yesterday).some(([a,b]) => a > b && time < b);
      const closed = /^(gesloten|closed)\b/i.test(today);
      const allDay = /^(24 uur|24 hours|altijd open|24\/7)\b/i.test(today);
      const ranges = spans(today);
      const known = closed || allDay || ranges.length || overnight;
      if (!known) {
        card.textContent = 'Openingstijden onbekend';
        return;
      }
      const open = overnight || allDay || (!closed && ranges.some(([a,b]) => time >= a && (a > b || time < b)));
      const badge = document.createElement('span');
      badge.className = 'open-now ' + (open ? 'is-open' : 'is-closed');
      badge.textContent = (open ? 'Nu geopend' : 'Gesloten') + (overnight || closed ? '' : ' · ' + today);
      card.replaceChildren(badge);
    });
  }
  refresh();
  setInterval(refresh, 30000);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(); });
})();
