#!/usr/bin/env python3
"""UI tests (TASK-53/54): validation, bridge mapping, screen flows, performance of a 5000-entry list.
Requires: python3 + playwright (chromium). No npm. A static server is started on its own on 127.0.0.1.
Usage:  python3 linux/ui/tests/ui_tests.py [port]      (exit code != 0 on failure)"""
import asyncio, http.server, json, os, re, sys, threading, functools
from playwright.async_api import async_playwright

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 18951
FAILS = []

def check(name, cond, extra=''):
    print(('PASS ' if cond else 'FAIL ') + name + (' ' + str(extra) if extra != '' else ''))
    if not cond: FAILS.append(name)

class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass

def serve():
    h = functools.partial(Quiet, directory=ROOT)
    srv = http.server.ThreadingHTTPServer(('127.0.0.1', PORT), h)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv

U = f'http://127.0.0.1:{PORT}/'

async def until(pg, js, timeout=8000):
    # page.evaluate is not subject to the page CSP (wait_for_function with a string is)
    for _ in range(timeout // 50):
        if await pg.evaluate(js): return True
        await pg.wait_for_timeout(50)
    return False

async def fresh(browser, hash_='start'):
    ctx = await browser.new_context(viewport={'width': 1280, 'height': 800}, reduced_motion='no-preference')
    await ctx.grant_permissions(['clipboard-read', 'clipboard-write'], origin=U.rstrip('/'))
    pg = await ctx.new_page(); pg.errs = []
    pg.on('console', lambda m: pg.errs.append(m.text) if m.type in ('error', 'warning') else None)
    pg.on('pageerror', lambda e: pg.errs.append('PAGEERR ' + str(e)))
    await pg.goto(U + '#' + hash_); await pg.wait_for_selector('#main > :not([hidden])'); await pg.wait_for_timeout(250)
    return pg

# ---------- Deck mode (TASK-65.5): 1280x800 without scrolling ----------
DECK_FIT = """(name) => {
  const bad = [], vis = (el) => el.offsetParent !== null && el.offsetHeight > 0;
  const chk = (el, n) => { if (el.scrollHeight > el.clientHeight + 1 || el.scrollWidth > el.clientWidth + 1) bad.push(n + ' ' + el.scrollHeight + '>' + el.clientHeight); };
  chk(document.documentElement, 'html'); chk(document.body, 'body'); const mainEl = document.getElementById('main'); if (mainEl) chk(mainEl, 'main');   // fidbek.html has no #main
  document.querySelectorAll('#app *, #fb *').forEach((el) => { const o = getComputedStyle(el).overflowY; if ((o === 'auto' || o === 'scroll') && vis(el)) chk(el, el.className || el.tagName); });
  // no overflow: an indivisible element is entirely on the page or entirely outside it
  const cut = (box, sel) => { const v = box.getBoundingClientRect(); box.querySelectorAll(sel).forEach((el) => { if (!vis(el)) return; const r = el.getBoundingClientRect();
    const inside = r.top >= v.top - 1 && r.bottom <= v.bottom + 1, outside = r.bottom <= v.top + 1 || r.top >= v.bottom - 1;
    if (!inside && !outside) bad.push('ucięty ' + (el.className || el.tagName) + ' ' + Math.round(r.top) + '-' + Math.round(r.bottom) + ' w ' + Math.round(v.top) + '-' + Math.round(v.bottom)); }); };
  document.querySelectorAll('.deck-view').forEach((v) => { if (vis(v)) cut(v, Deck.BREAK); });
  document.querySelectorAll('.hist-scroll').forEach((v) => { if (vis(v)) cut(v, '.hrow, .hist-head'); });
  // everything visible in the 1280x800 window
  document.querySelectorAll('#app button, #app input, #app select, #app textarea, #fb button, #fb textarea').forEach((el) => { if (!vis(el)) return; const r = el.getBoundingClientRect();
    const clip = el.closest('.deck-view, .hist-scroll'); if (clip) { const v = clip.getBoundingClientRect(); if (r.bottom <= v.top + 1 || r.top >= v.bottom - 1) return; }
    if (r.right > innerWidth + 1 || r.bottom > innerHeight + 1 || r.left < -1 || r.top < -1) bad.push('poza oknem ' + (el.textContent || el.className).trim().slice(0, 30)); });
  return bad; }"""

async def deck_page(browser, hash_, query='?ui=deck', init=None):
    ctx = await browser.new_context(viewport={'width': 1280, 'height': 800})
    await ctx.add_init_script("try{localStorage.setItem('diktilo.feature.modes','1');localStorage.setItem('diktilo.feature.saveTargets','1')}catch(e){}")
    if init: await ctx.add_init_script(init)
    pg = await ctx.new_page(); pg.errs = []
    pg.on('pageerror', lambda e: pg.errs.append('PAGEERR ' + str(e)))
    await pg.goto(U + query + '#' + hash_); await pg.wait_for_selector('#main > :not([hidden])'); await pg.wait_for_timeout(450)
    return ctx, pg

SHOTS = os.environ.get('DIKTILO_DECK_SHOTS')
async def deck_fit(pg, name, problems):
    await pg.wait_for_timeout(180)
    bad = await pg.evaluate(DECK_FIT, name)
    if bad: problems.append(name + ': ' + '; '.join(bad[:4]))
    if SHOTS: await pg.screenshot(path=os.path.join(SHOTS, name + '.png'))

async def deck_pages(pg, name, problems, scope='#main'):
    """Checks every page of the visible Deck.paged (Next until the end); returns the number of pages."""
    n = 1; await deck_fit(pg, name + '-s1', problems)
    for _ in range(12):
        nxt = await pg.query_selector(scope + ' .deck-pager:not([hidden]) .deck-next:not([disabled])')
        if not nxt: break
        await nxt.click(); n += 1; await deck_fit(pg, name + '-s' + str(n), problems)
    return n

async def deck_history_tests(b, problems):
    """TASK-66.3: History on the Deck - header in one row, row of 3 lines without a caption, meta in one mono line,
    the Koncowy/Surowy (Final/Raw) toggle only when they differ, trash with aria-label and confirmation, 1 : 1.5 layout at 1280x800."""
    ctx, pg = await deck_page(b, 'history'); await pg.wait_for_selector('.hrow')
    rc = "(s) => { const r = document.querySelector(s).getBoundingClientRect(); return { l: r.left, t: r.top, r: r.right, b: r.bottom, w: r.width, h: r.height, cy: (r.top + r.bottom) / 2 }; }"
    hd, tt, ct, se = [await pg.evaluate(rc, s) for s in ('.hist-header', '.hist-header .screen-title', '.hist-header .chip', '.hist-header #hist-search')]
    sw = await pg.evaluate(rc, '.hist-search-wrap'); pane = await pg.evaluate(rc, '.hist-pane'); det = await pg.evaluate(rc, '.hist-detail')
    check('historia deck: naglowek w jednym wierszu (tytul, licznik, pole szukania w tej samej linii; pole ~460 px po prawej)',
          abs(tt['cy'] - se['cy']) < 6 and abs(ct['cy'] - se['cy']) < 6 and 455 <= sw['w'] <= 465 and abs(sw['r'] - hd['r']) < 2 and tt['r'] < ct['l'] < sw['l'] and sw['b'] <= pane['t'], (tt, ct, sw, pane['t']))
    r = await pg.evaluate("""() => { const row = document.querySelector('.hrow'), tx = row.querySelector('.hrow-text'), lh = parseFloat(getComputedStyle(tx).lineHeight);
      const long = [...document.querySelectorAll('.hrow-text')].filter(e => e.scrollHeight > e.clientHeight + 1);
      return { time: document.querySelectorAll('.hrow-time, .hrow-meta, .row-meta').length, clamp: getComputedStyle(tx).webkitLineClamp, maxLines: Math.max(...[...document.querySelectorAll('.hrow-text')].map(e => Math.round(e.getBoundingClientRect().height / lh))),
        threeLines: long.length > 0 && long.every(e => Math.round(e.getBoundingClientRect().height / lh) === 3), rowH: Math.round(row.getBoundingClientRect().height), aria: row.getAttribute('aria-label').length > 30, rows: document.querySelectorAll('.hrow').length }; }""")
    check('historia deck: wiersz = max 3 linie tekstu, bez godziny i podpisu (czytnik ma pelna date w aria-label)', r['time'] == 0 and r['clamp'] == '3' and r['maxLines'] == 3 and r['threeLines'] and r['aria'], r)
    rows_per_page = r['rows']
    r = await pg.evaluate("""() => { const m = document.querySelector('.hist-meta-line'), cs = getComputedStyle(m), lh = parseFloat(cs.lineHeight) || parseFloat(cs.fontSize) * 1.3;
      return { text: m.textContent, one: m.getBoundingClientRect().height < lh * 1.6, nowrap: cs.whiteSpace, mono: /mono|Mono|Menlo/.test(cs.fontFamily), dl: !!document.querySelector('dl.hist-meta'), src: document.querySelector('.hist-detail').textContent.includes('Źródło') }; }""")
    check('historia deck: metadane = jedna linia mono bez pola Zrodlo', r['one'] and r['nowrap'] == 'nowrap' and r['mono'] and not r['dl'] and not r['src'] and r['text'].count(' · ') == 3, r)
    ratio = det['w'] / pane['w']
    check('historia deck: lista : podglad = 1 : 1,5', 1.46 <= ratio <= 1.54 and det['l'] > pane['r'], (round(ratio, 3), pane['w'], det['w']))
    # the Koncowy/Surowy (Final/Raw) toggle only when the texts differ
    r1 = await pg.evaluate("[!!document.querySelector('.hist-detail .segmented'), document.querySelector('.screen.hist')._api.recs[0].raw_text !== document.querySelector('.screen.hist')._api.recs[0].final_text]")
    await pg.get_by_role('radio', name='Surowy').click()
    raw_shown = await pg.evaluate("document.querySelector('.hist-text').textContent === document.querySelector('.screen.hist')._api.recs[0].raw_text")
    await pg.evaluate("(() => { const a = document.querySelector('.screen.hist')._api; a.recs[1].raw_text = a.recs[1].final_text; })()")
    await pg.locator('.hrow').nth(1).click(); await pg.wait_for_timeout(120)
    r2 = await pg.evaluate("""() => { const a = document.querySelector('.screen.hist')._api, id = document.querySelector('.hrow[aria-selected=true]').id;
      return [id === 'hr-' + a.recs[1].id, !!document.querySelector('.hist-detail .segmented'), document.querySelector('.hist-text').textContent === a.recs[1].final_text, document.querySelector('.hist-detail').textContent.includes('taki sam')]; }""")
    await deck_fit(pg, 'historia-bez-przelacznika', problems)
    await pg.locator('.hrow').nth(2).click(); await pg.wait_for_timeout(120)
    r3 = await pg.evaluate("[!!document.querySelector('.hist-detail .segmented'), document.querySelector('.hist-text').textContent === document.querySelector('.screen.hist')._api.recs[2].raw_text]")
    check('historia deck: przelacznik Koncowy/Surowy tylko gdy teksty sie roznia (wpis z identycznymi: brak przelacznika i komunikatu, tekst koncowy)',
          r1 == [True, True] and raw_shown and r2 == [True, False, True, False] and r3 == [True, True], (r1, raw_shown, r2, r3))
    # buttons: one row, trash on the right with an accessible name, confirmation by a second press
    await pg.locator('.hrow').nth(0).click(); await pg.wait_for_timeout(120)
    r = await pg.evaluate("""() => { const q = (s) => document.querySelector(s), A = q('.hist-actions').getBoundingClientRect(), d = q('[data-del]').getBoundingClientRect();
      const bs = [...q('.hist-actions').querySelectorAll('button')].map(x => x.getBoundingClientRect()), lbl = q('[data-del] .hist-del-label');
      return { oneRow: bs.length >= 2 && bs.every(x => Math.abs(x.top - bs[0].top) < 2), last: q('.hist-actions').lastElementChild === q('[data-del]'), right: Math.abs(A.right - d.right) < 2,
        aria: q('[data-del]').getAttribute('aria-label'), title: q('[data-del]').title, icon: !!q('[data-del] svg'), hidden: getComputedStyle(lbl).display === 'none', size: Math.round(d.width) + 'x' + Math.round(d.height),
        kind: q('[data-del]').tagName, noDlText: !q('[data-del]').textContent.includes('Usuń') || getComputedStyle(lbl).display === 'none' }; }""")
    check('historia deck: przyciski w jednym rzedzie, Usun = ikona kosza po prawej z aria-label i title', r['oneRow'] and r['last'] and r['right'] and r['aria'] == 'Usuń wpis' and r['title'] == 'Usuń wpis' and r['icon'] and r['hidden'] and r['size'] == '56x56', r)
    n0 = await pg.evaluate("Bridge.historyCount('')")
    await pg.focus('[data-del]'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(120)
    r = await pg.evaluate("""() => { const d = document.querySelector('[data-del]'), A = document.querySelector('.hist-actions'); return { armed: d.classList.contains('is-armed'), aria: d.getAttribute('aria-label'), label: getComputedStyle(d.querySelector('.hist-del-label')).display,
      labelText: d.querySelector('.hist-del-label').textContent, fits: d.getBoundingClientRect().right <= A.getBoundingClientRect().right + 1 && A.scrollWidth <= A.clientWidth + 1 }; }""")
    n1 = await pg.evaluate("Bridge.historyCount('')")
    check('historia deck: kosz po 1. nacisnieciu = potwierdzenie z napisem (nie sam kolor), wpis jeszcze jest', r.pop('label') != 'none' and r == {'armed': True, 'aria': 'Potwierdź usunięcie', 'labelText': 'Potwierdź usunięcie', 'fits': True} and n1 == n0, (r, n0, n1))
    await deck_fit(pg, 'historia-kosz-potwierdzenie', problems)
    await pg.wait_for_timeout(4300)
    r = await pg.evaluate("[document.querySelector('[data-del]').classList.contains('is-armed'), document.querySelector('[data-del]').getAttribute('aria-label')]")
    check('historia deck: potwierdzenie wygasa po 4 s', r == [False, 'Usuń wpis'], r)
    await pg.focus('[data-del]'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(80); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(300)
    n2 = await pg.evaluate("Bridge.historyCount('')")
    check('historia deck: drugie nacisniecie usuwa wpis', n2 == n0 - 1, (n0, n2))
    # down arrow from the last row of the page = next page, focus on its first row; up goes back
    last = await pg.evaluate("document.querySelectorAll('.hrow').length"); await pg.locator('.hrow').nth(last - 1).focus(); await pg.keyboard.press('ArrowDown'); await pg.wait_for_timeout(150)
    r = await pg.evaluate("[document.activeElement.classList.contains('hrow'), +document.activeElement.getAttribute('aria-posinset'), document.querySelector('.screen.hist').dataset.page]")
    await pg.keyboard.press('ArrowUp'); await pg.wait_for_timeout(150)
    r2 = await pg.evaluate("[+document.activeElement.getAttribute('aria-posinset'), document.querySelector('.screen.hist').dataset.page]")
    check('historia deck: strzalki przechodza przez granice strony listy (w dol: nastepna strona, w gore: poprzednia)', r[0] and r[1] == last + 1 and r[2] == '2' and r2 == [last, '1'], (last, r, r2))
    # mode with live data: the first entry shifted, speed does not break the layout; further pages fit in the window
    await pg.click('.hist-pane .deck-next'); await deck_fit(pg, 'historia-strona-2', problems)
    check('historia deck: ' + str(rows_per_page) + ' wpisow na stronie (3-liniowe wiersze 100 px, strona z naglowkiem dnia)', 4 <= rows_per_page <= 6, rows_per_page)
    check('deck: brak bledow JS (Historia, kosz i przelacznik)', not pg.errs, pg.errs); await ctx.close()

async def deck_tests(b):
    if SHOTS: os.makedirs(SHOTS, exist_ok=True)
    # enabling: desktop unchanged, ?ui=deck, the shell's startup script (__DIKTILO_UI__), ?ui=desktop wins
    ctx, pg = await deck_page(b, 'settings', query='')
    r = await pg.evaluate("""() => ({ cls: document.documentElement.className, ui: document.documentElement.dataset.ui, deck: Deck.on, paged: document.querySelectorAll('.deck-paged, .deck-tabs').length,
      side: document.querySelector('.sidebar').getBoundingClientRect().width, ov: getComputedStyle(document.getElementById('main')).overflowY, hit: getComputedStyle(document.documentElement).getPropertyValue('--hit').trim() })""")
    check('deck: desktop bez flagi bez zmian (bez klasy, sidebar 220, main przewijany, cele 44)', r == {'cls': '', 'ui': 'desktop', 'deck': False, 'paged': 0, 'side': 220, 'ov': 'auto', 'hit': '44px'}, r)
    await pg.goto(U + '#history'); await pg.reload(); await pg.wait_for_selector('.hrow')
    r = await pg.evaluate("[getComputedStyle(document.querySelector('.hist-scroll')).overflowY, document.querySelectorAll('.deck-pager').length]")
    check('deck: desktop Historia z przewijana lista jak wczesniej', r == ['auto', 0], r)
    r = await pg.evaluate("""() => ({ time: !!document.querySelector('.hrow-time'), meta: !!document.querySelector('.hrow-meta'), dl: !!document.querySelector('dl.hist-meta'), tabs: !!document.querySelector('.hist-detail .segmented'),
      src: document.querySelector('.hist-detail').textContent.includes('Źródło'), searchInHeader: !!document.querySelector('.screen-header #hist-search'), del: document.querySelector('[data-del]').textContent.trim(), delLabel: document.querySelector('[data-del]').getAttribute('aria-label') })""")
    check('deck: desktop Historia bez zmian (godzina i podpis w wierszu, dl z Zrodlem, przelacznik, Usun wpis z napisem, szukanie pod naglowkiem)',
          r == {'time': True, 'meta': True, 'dl': True, 'tabs': True, 'src': True, 'searchInHeader': False, 'del': 'Usuń wpis', 'delLabel': None}, r)
    await ctx.close()
    for label, q, init, want in [('?ui=deck', '?ui=deck', None, 'deck'), ('__DIKTILO_UI__ z powloki', '', 'window.__DIKTILO_UI__ = "deck";', 'deck'),
                                 ('?ui=desktop wygrywa', '?ui=desktop', 'window.__DIKTILO_UI__ = "deck";', 'desktop')]:
        ctx, pg = await deck_page(b, 'start', query=q, init=init)
        r = await pg.evaluate("[document.documentElement.dataset.ui, document.documentElement.classList.contains('deck'), Deck.on]")
        check('deck: wlaczanie ' + label, r == [want, want == 'deck', want == 'deck'], r)
        await ctx.close()

    problems = []
    # Start (also during a recording with long live text)
    ctx, pg = await deck_page(b, 'start'); await deck_fit(pg, 'start', problems)
    r = await pg.evaluate("[getComputedStyle(document.documentElement).getPropertyValue('--hit').trim(), Math.round(document.querySelector('.nav-item').getBoundingClientRect().height), Math.round(document.querySelector('#rec-btn').getBoundingClientRect().height)]")
    check('deck: duze cele (hit 56, nawigacja >= 60, Nagrywaj >= 56)', r[0] == '56px' and r[1] >= 60 and r[2] >= 56, r)
    await pg.click('#rec-btn'); await pg.wait_for_timeout(300)
    await pg.evaluate("document.querySelector('.live-text').textContent = 'Bardzo długi tekst na żywo. '.repeat(60)")
    await deck_fit(pg, 'start-nagrywanie', problems); await pg.click('#rec-btn')
    check('deck: brak bledow JS (Start)', not pg.errs, pg.errs); await ctx.close()
    # History: list in pages, buttons and PageDown, focus on the row
    ctx, pg = await deck_page(b, 'history'); await pg.wait_for_selector('.hrow')
    await deck_fit(pg, 'historia-s1', problems)
    r1 = await pg.evaluate("[document.querySelector('.hist-pane .deck-page-label').textContent, document.querySelectorAll('.hrow').length]")
    await pg.click('.hist-pane .deck-next'); await deck_fit(pg, 'historia-s2', problems)
    r2 = await pg.evaluate("document.querySelector('.hist-pane .deck-page-label').textContent")
    await pg.focus('.hrow'); await pg.keyboard.press('PageDown'); await pg.wait_for_timeout(120)
    r3 = await pg.evaluate("[document.querySelector('.hist-pane .deck-page-label').textContent, document.activeElement.classList.contains('hrow'), document.querySelector('.screen.hist').dataset.page]")
    check('deck: Historia stronicowana (Nastepna, PageDown, fokus na wierszu)', r1[0].startswith('Wpisy 1–') and 3 <= r1[1] <= 12 and r2 != r1[0] and r3[1] and r3[2] == '3', (r1, r2, r3))
    # long text in the preview: pages of whole lines instead of scrolling
    await pg.evaluate("""() => { const el = document.querySelector('.hist-text'); el.textContent = 'Długi wpis do podglądu na Decku. '.repeat(120); window.dispatchEvent(new Event('resize')); }""")
    await pg.evaluate("document.querySelector('.deck-text').style.flexBasis = '0px'"); await pg.wait_for_timeout(250)
    r = await pg.evaluate("""() => { const el = document.querySelector('.hist-text'), lh = parseFloat(getComputedStyle(el).lineHeight); const bar = document.querySelector('.deck-text .deck-pager');
      return [!bar.hidden, Math.abs(el.clientHeight / lh - Math.round(el.clientHeight / lh)) < 0.01, getComputedStyle(el).overflowY]; }""")
    check('deck: dlugi tekst w podgladzie dzielony na strony calych linii', r == [True, True, 'hidden'], r)
    await deck_fit(pg, 'historia-dlugi-tekst', problems)
    check('deck: brak bledow JS (Historia)', not pg.errs, pg.errs); await ctx.close()
    await deck_history_tests(b, problems)
    await deck_modes_tests(b, problems)
    await deck_settings_tests(b, problems)
    # Settings: every tab and every page
    ctx, pg = await deck_page(b, 'settings'); await pg.wait_for_selector('.deck-tab')
    ntab = await pg.evaluate("document.querySelectorAll('.deck-tab').length"); total = 0
    for i in range(ntab):
        await pg.click(f'.deck-tab >> nth={i}')
        total += await deck_pages(pg, f'ustawienia-{i}', problems, '.deck-tabpanel:not([hidden])')
    check('deck: Ustawienia = 5 zakladek-grup podzielonych na strony', ntab == 5 and total > ntab, (ntab, total))
    # focus on a field from another page switches the page (Tab / gamepad)
    multi = await pg.evaluate("""() => { const tabs = [...document.querySelectorAll('.deck-tab')]; for (let i = 0; i < tabs.length; i++) { tabs[i].click();
        const h = document.querySelector('.deck-tabpanel:not([hidden]) .deck-paged'); if (h && h.dataset.pages !== '1') return i; } return -1; }""")
    await pg.wait_for_timeout(200)
    r = await pg.evaluate("""() => { const h = document.querySelector('.deck-tabpanel:not([hidden]) .deck-paged'); const v = h.querySelector('.deck-view').getBoundingClientRect();
        const last = [...h.querySelectorAll('.deck-content input, .deck-content button, .deck-content textarea, .deck-content select')].filter(e => e.offsetParent).pop(); last.focus();
        return new Promise(res => setTimeout(() => { const r = last.getBoundingClientRect(), v2 = h.querySelector('.deck-view').getBoundingClientRect(); res([h.dataset.page, h.dataset.pages, r.top >= v2.top - 1 && r.bottom <= v2.bottom + 1]); }, 150)); }""")
    check('deck: fokus na polu z dalszej strony przelacza strone', multi >= 0 and r[0] == r[1] and r[2], (multi, r))
    check('deck: brak bledow JS (Ustawienia)', not pg.errs, pg.errs); await ctx.close()
    check('deck: kazdy ekran/strona miesci sie w 1280x800 bez przewijania i bez uciec', not problems, problems)


# ---------- Settings on the Deck (TASK-66.5): groups, "?" hints, save state, keys, microphone ----------
SET_Q = "(s) => document.querySelector(s)"
async def set_tab(pg, i):
    await pg.click(f'.deck-tab >> nth={i}'); await pg.wait_for_timeout(260)

async def deck_settings_tests(b, problems):
    ctx, pg = await deck_page(b, 'settings'); await pg.wait_for_selector('.deck-tab'); await pg.wait_for_timeout(300)
    # (1) five groups = vertical tabs with full names
    r = await pg.evaluate("""() => ({ names: [...document.querySelectorAll('.deck-tab')].map(x => x.textContent.trim()), orient: document.querySelector('.deck-tablist').getAttribute('aria-orientation'),
      clipped: [...document.querySelectorAll('.deck-tab')].filter(x => x.scrollWidth > x.clientWidth + 1 || x.scrollHeight > x.clientHeight + 1).length, col: document.querySelector('.deck-tablist').getBoundingClientRect().width,
      stacked: [...document.querySelectorAll('.deck-tab')].every((x, i, a) => i === 0 || x.getBoundingClientRect().top > a[i - 1].getBoundingClientRect().top) })""")
    check('ustawienia deck: 5 grup jako pionowe zakladki z pelnymi nazwami (bez ucietych)', r['names'] == ['Wygląd', 'Serwer', 'Skrót i nagrywanie', 'Wklejanie i sygnalizacja', 'Zaawansowane'] and r['orient'] == 'vertical'
          and r['clipped'] == 0 and r['stacked'], r)
    # (1b) contents of the groups
    FIELDS = """() => { const p = document.querySelector('.deck-tabpanel:not([hidden])'); const own = (e) => !e.closest('.adv-body');
      return { fields: [...p.querySelectorAll('[data-field]')].filter(e => own(e)).map(e => e.dataset.field), adv: [...p.querySelectorAll('.adv-body [data-field]')].map(e => e.dataset.field),
        subs: [...p.querySelectorAll('.sub-title')].map(e => e.textContent) }; }"""
    got = []
    for i in range(5): await set_tab(pg, i); got.append(await pg.evaluate(FIELDS))
    check('ustawienia deck: Serwer = adres, model, klucz, jezyk', got[1]['fields'] == ['speaches_url', 'model', 'speaches_api_key', 'language'], got[1])
    check('ustawienia deck: Skrot i nagrywanie = skrot, tryb, metoda, mikrofon; reszta w zwijanym bloku (bez mikrofonu)',
          got[2]['fields'] == ['hotkey', 'hotkey_mode', 'hotkey_backend', 'audio_device'] and got[2]['adv'] == ['hotkey_max_recording_secs', 'hotkey_debounce_ms'], got[2])
    check('ustawienia deck: Wklejanie i sygnalizacja = sposob, skrot wklejania, sygnalizacja', got[3]['fields'] == ['paste_mode', 'paste_shortcut', 'feedback'], got[3])
    check('ustawienia deck: Zaawansowane = LLM, tekst, tryby, dodatkowe z podtytulami',
          got[4]['subs'] == ['Poprawianie tekstu (LLM)', 'Przetwarzanie tekstu', 'Własne tryby', 'Dodatkowe'] and got[4]['fields'][:5] == ['llm_endpoint', 'llm_model', 'llm_api_key', 'prewarm_enabled', 'llm_system_prompt']
          and {'engine', 'local_model', 'local_server_path', 'text_formatting', 'replacements'} <= set(got[4]['fields']) and 'hotkey_label' not in got[4]['fields'], got[4])
    # (8) description of the Wlasne tryby (Custom modes) feature: visible text in Advanced (on the page where it lies)
    await set_tab(pg, 4)
    seen = False; n = 0
    for _ in range(8):
        vis = await pg.evaluate("""() => { const e = document.querySelector('.deck-tabpanel:not([hidden]) .info-row'), v = document.querySelector('.deck-tabpanel:not([hidden]) .deck-view').getBoundingClientRect(), r = e.getBoundingClientRect();
          return { inView: r.top >= v.top - 1 && r.bottom <= v.bottom + 1, text: e.textContent, big: parseFloat(getComputedStyle(e.querySelector('p')).fontSize) >= 16 }; }""")
        if vis['inView']: seen = True; break
        nxt = await pg.query_selector('.deck-tabpanel:not([hidden]) .deck-pager:not([hidden]) .deck-next:not([disabled])')
        if not nxt: break
        await nxt.click(); await pg.wait_for_timeout(250)
    check('ustawienia deck: opis funkcji "Wlasne tryby" (feat.modes.*) widoczny w Zaawansowane jako tekst', seen and 'Tryby to osobne profile dyktowania' in vis['text'] and 'Dopóki tryby są wyłączone' in vis['text'] and 'ekranie Tryby' in vis['text'] and vis['big'], vis)
    await deck_fit(pg, 'ustawienia-opis-trybow', problems)
    # a subtitle never alone at the bottom of a page: right below it (in the view) there is a row
    orph = []; await set_tab(pg, 4)
    for k in range(8):
        o = await pg.evaluate("""() => { const p = document.querySelector('.deck-tabpanel:not([hidden])'), v = p.querySelector('.deck-view').getBoundingClientRect(), bad = [];
          p.querySelectorAll('.sub-title').forEach(s => { const r = s.getBoundingClientRect(); if (r.top < v.top - 1 || r.bottom > v.bottom + 1) return;
            const next = [...p.querySelectorAll('.setting-row')].filter(x => x.offsetParent && x.getBoundingClientRect().top >= r.bottom - 1 && x.getBoundingClientRect().bottom <= v.bottom + 1 && x.getBoundingClientRect().top - r.bottom < 40);
            if (!next.length) bad.push(s.textContent); }); return bad; }""")
        orph += o
        nxt = await pg.query_selector('.deck-tabpanel:not([hidden]) .deck-pager:not([hidden]) .deck-next:not([disabled])')
        if not nxt: break
        await nxt.click(); await pg.wait_for_timeout(250)
    check('ustawienia deck: podtytul grupy nie zostaje sam na dole strony', not orph, orph)

    # (3) hints: "?" next to the name, collapsed, A expands under the field, reachable by gamepad, field focus order unchanged
    await set_tab(pg, 1)
    r = await pg.evaluate("""() => { const rows = [...document.querySelectorAll('.deck-tabpanel:not([hidden]) .setting-row')];
      return rows.map(x => { const b = x.querySelector('.help-btn'), hnt = x.querySelector('.setting-hint');
        return { f: x.dataset.field, btn: !!b, aria: b && b.getAttribute('aria-label'), exp: b && b.getAttribute('aria-expanded'), ctl: b && b.getAttribute('aria-controls') === (hnt && hnt.id), hidden: hnt && hnt.hidden, sameLine: b && Math.abs(b.getBoundingClientRect().top - x.querySelector('.setting-title').getBoundingClientRect().top) < 30,
          size: b && Math.round(b.getBoundingClientRect().width) }; }); }""")
    check('ustawienia deck: kazdy wiersz z podpowiedzia ma przycisk "?" (aria-label "Podpowiedz: ...", aria-expanded=false, aria-controls) przy nazwie, tresc zwinieta',
          len(r) == 4 and all(x['btn'] and x['aria'].startswith('Podpowiedź: ') and x['exp'] == 'false' and x['ctl'] and x['hidden'] and x['sameLine'] and x['size'] >= 48 for x in r), r)
    await pg.focus('.deck-tab[aria-selected=true]'); await pg.keyboard.press('ArrowRight')
    r1 = await pg.evaluate("[!!document.activeElement.closest('.deck-tabpanel'), !!document.activeElement.closest('[data-field]'), document.querySelector('.deck-tabs').dataset.tab]")
    check('ustawienia deck: w prawo z zakladki = do pol jej grupy (regula zakladek bez zmian, wybor podaza za fokusem)', r1 == [True, True, '1'], r1)
    await pg.focus('[data-field=speaches_url] input'); await pg.keyboard.press('ArrowLeft')
    r2 = await pg.evaluate("[document.activeElement.classList.contains('help-btn'), document.activeElement.closest('[data-field]').dataset.field]")
    await pg.focus('[data-field=speaches_url] input'); await pg.keyboard.press('ArrowDown')
    r3 = await pg.evaluate("[document.activeElement.tagName, document.activeElement.closest('[data-field]').dataset.field]")
    check('ustawienia deck: "?" osiagalne padem (w lewo z pola), a strzalka w dol z pola idzie do pola nastepnego wiersza (nie do "?")', r2 == [True, 'speaches_url'] and r3 == ['INPUT', 'model'], (r2, r3))
    await pg.focus('[data-field=speaches_url] .help-btn'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("""() => { const x = document.querySelector('[data-field=speaches_url]'), b = x.querySelector('.help-btn'), hnt = x.querySelector('.setting-hint');
      return { exp: b.getAttribute('aria-expanded'), vis: !hnt.hidden && hnt.offsetParent !== null, text: hnt.textContent, below: hnt.getBoundingClientRect().top >= x.querySelector('.setting-title').getBoundingClientRect().bottom - 1, focus: document.activeElement === b }; }""")
    check('ustawienia deck: A na "?" rozwija podpowiedz pod nazwa (fokus zostaje na "?")', r['exp'] == 'true' and r['vis'] and 'http://' in r['text'] and r['below'] and r['focus'], r)
    await deck_fit(pg, 'ustawienia-podpowiedz', problems)
    await pg.keyboard.press('Enter'); await pg.wait_for_timeout(120)
    check('ustawienia deck: drugie A zwija podpowiedz', await pg.evaluate("document.querySelector('[data-field=speaches_url] .help-btn').getAttribute('aria-expanded') === 'false' && document.querySelector('[data-field=speaches_url] .setting-hint').hidden"))

    # (4) save state in the header, field error under the field
    st = lambda: pg.evaluate("[document.querySelector('.save-state').textContent, document.querySelector('.save-state').classList.contains('is-bad'), document.querySelector('.save-state').getAttribute('role'), document.querySelectorAll('.toast').length]")
    s0 = await st()
    await pg.fill('[data-field=model] input', 'Systran/faster-whisper-base'); await pg.dispatch_event('[data-field=model] input', 'change'); await pg.wait_for_timeout(250)
    s1 = await st()
    await pg.fill('[data-field=speaches_url] input', 'ftp://zly'); await pg.dispatch_event('[data-field=speaches_url] input', 'change'); await pg.wait_for_timeout(200)
    s2 = await st(); fe = await pg.evaluate("[document.querySelector('[data-field=speaches_url] .field-error').offsetParent !== null, document.querySelector('[data-field=speaches_url] .field-error').textContent]")
    await pg.evaluate("(() => { const i = document.querySelector('[data-field=hotkey_max_recording_secs] input'); i.value = '0'; i.dispatchEvent(new Event('change', { bubbles: true })); })()"); await pg.wait_for_timeout(200)
    s3 = await st(); adv_open = await pg.evaluate("document.querySelector('.adv-toggle').getAttribute('aria-expanded')")
    await pg.fill('[data-field=speaches_url] input', 'https://stt.example.net'); await pg.dispatch_event('[data-field=speaches_url] input', 'change'); await pg.wait_for_timeout(200)
    await pg.evaluate("(() => { const i = document.querySelector('[data-field=hotkey_max_recording_secs] input'); i.value = '120'; i.dispatchEvent(new Event('input', { bubbles: true })); i.dispatchEvent(new Event('change', { bubbles: true })); })()"); await pg.wait_for_timeout(250)
    s4 = await st()
    await deck_fit(pg, 'ustawienia-stan-zapisu', problems)
    check('ustawienia deck: naglowek stale pokazuje stan: start "✓ Wszystkie zmiany zapisane", po zapisie z godzina, bez toastu',
          s0 == ['✓ Wszystkie zmiany zapisane', False, 'status', 0] and re.fullmatch(r'✓ Wszystkie zmiany zapisane, \d\d:\d\d', s1[0]) and not s1[1] and s1[3] == 0, (s0, s1))
    check('ustawienia deck: blad pola = "✕ N pol nie zapisanych" w naglowku (liczba pol), blad nadal pod polem, zwiniety blok z bledem sam sie rozwija',
          s2[0] == '✕ 1 pole nie zapisane' and s2[1] and fe[0] and 'http' in fe[1] and s3[0] == '✕ 2 pola nie zapisane' and adv_open == 'true', (s2, fe, s3, adv_open))
    check('ustawienia deck: po poprawieniu pol naglowek wraca do "✓ ... zapisane, HH:MM"', re.fullmatch(r'✓ Wszystkie zmiany zapisane, \d\d:\d\d', s4[0]) and not s4[1], s4)
    check('ustawienia deck: zapis pole po polu jak dotad (config ma nowy model i adres)', await pg.evaluate("Bridge.getConfig().then(c => [c.model, c.speaches_url, c.hotkey_max_recording_secs])") == ['Systran/faster-whisper-base', 'https://stt.example.net', 120])

    # (5) API keys: state in words + Zmien / Usun klucz (Change / Delete key), the field only after A (on-screen keyboard)
    await set_tab(pg, 1)
    KEYROW = """(f) => { const row = document.querySelector('[data-field=' + f + ']'); return { state: row.querySelector('.secret-state').textContent, btns: [...row.querySelectorAll('.btn')].filter(b => b.offsetParent).map(b => b.textContent.trim()),
      pw: [...row.querySelectorAll('input[type=password]')].filter(i => i.offsetParent).length, aria: [...row.querySelectorAll('.btn')].filter(b => b.offsetParent).map(b => b.getAttribute('aria-label')) }; }"""
    k0 = await pg.evaluate(KEYROW, 'speaches_api_key')
    check('klucz deck: brak klucza = stan slowem "Brak klucza" + "Dodaj klucz", bez widocznego pola hasla', k0['state'] == 'Brak klucza' and k0['btns'] == ['Dodaj klucz'] and k0['pw'] == 0 and k0['aria'] == ['Dodaj klucz: Klucz API serwera'], k0)
    await pg.focus('[data-field=speaches_api_key] .btn >> nth=0'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(200)
    ko = await pg.evaluate("[Keyboard.isOpen(), Keyboard.element().type, !!document.querySelector('.kbd-dock')]")
    await pg.keyboard.type('sekretny-klucz-xyz'); await pg.wait_for_timeout(100)
    kp = await pg.evaluate("document.querySelector('.kbd-preview').textContent")
    await pg.keyboard.press('Escape'); await pg.wait_for_timeout(300)
    k1 = await pg.evaluate(KEYROW, 'speaches_api_key'); html = await pg.content()
    kf = await pg.evaluate("[document.activeElement.textContent, Keyboard.isOpen(), document.querySelectorAll('input[type=password]').length && [...document.querySelectorAll('input[type=password]')].every(i => i.value === '')]")
    check('klucz deck: A na "Dodaj klucz" otwiera klawiature ekranowa (pole hasla, echo zamaskowane), B zapisuje, fokus wraca na przycisk, sekretu nie ma w DOM',
          ko == [True, 'password', True] and 'sekretny' not in kp and len(kp) >= 18 and k1['state'] == 'Klucz zapisany' and k1['btns'] == ['Zmień', 'Usuń klucz'] and 'sekretny-klucz-xyz' not in html and kf == ['Zmień', False, True]
          and await pg.evaluate("Bridge.getConfig().then(c => c.speaches_api_key)") == '***', (ko, kp, k1, kf))
    # Zmien (Change) without typing changes nothing; Usun klucz (Delete key) needs a second A, the confirmation expires when focus changes
    await pg.focus('[data-field=speaches_api_key] .btn >> nth=0'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(150); await pg.keyboard.press('Escape'); await pg.wait_for_timeout(200)
    still = await pg.evaluate("Bridge.getConfig().then(c => c.speaches_api_key)")
    await pg.focus('[data-field=speaches_api_key] .btn >> nth=1'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(150)
    a1 = await pg.evaluate("[document.activeElement.textContent.trim(), document.activeElement.getAttribute('aria-label'), document.activeElement.classList.contains('is-armed')]"); mid = await pg.evaluate("Bridge.getConfig().then(c => c.speaches_api_key)")
    await pg.focus('[data-field=speaches_api_key] .btn >> nth=0'); await pg.wait_for_timeout(100)
    a2 = await pg.evaluate("document.querySelectorAll('[data-field=speaches_api_key] .btn')[1].textContent.trim()")
    await pg.focus('[data-field=speaches_api_key] .btn >> nth=1'); await pg.keyboard.press('Enter'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(300)
    k2 = await pg.evaluate(KEYROW, 'speaches_api_key'); fa = await pg.evaluate("document.activeElement.textContent.trim()")
    check('klucz deck: "Zmien" bez wpisu nic nie zmienia; "Usun klucz" = potwierdzenie slowem (drugie A), wygasa po zmianie fokusu, po usunieciu stan "Brak klucza" i fokus na "Dodaj klucz"',
          still == '***' and a1 == ['Potwierdź usunięcie', 'Potwierdź usunięcie: Klucz API serwera', True] and mid == '***' and a2 == 'Usuń klucz' and k2['state'] == 'Brak klucza' and k2['btns'] == ['Dodaj klucz']
          and await pg.evaluate("Bridge.getConfig().then(c => c.speaches_api_key)") is None and fa == 'Dodaj klucz', (still, a1, mid, a2, k2, fa))
    # LLM key in Advanced: "***" passes when another field is saved (the core keeps the key)
    await set_tab(pg, 4)
    kl = await pg.evaluate(KEYROW, 'llm_api_key')
    await pg.fill('[data-field=llm_model] input', 'openai/gpt-4o'); await pg.dispatch_event('[data-field=llm_model] input', 'change'); await pg.wait_for_timeout(250)
    kl2 = await pg.evaluate(KEYROW, 'llm_api_key'); cfgk = await pg.evaluate("Bridge.getConfig().then(c => [c.llm_api_key, c.llm_model])")
    check('klucz deck: klucz LLM = "Klucz zapisany" + Zmien / Usun klucz; zapis innego pola zachowuje klucz ("***")',
          kl['state'] == 'Klucz zapisany' and kl['btns'] == ['Zmień', 'Usuń klucz'] and kl2['state'] == 'Klucz zapisany' and cfgk == ['***', 'openai/gpt-4o'], (kl, kl2, cfgk))

    # (6) shortcut and recording: shortcut (label from the core), mode, method; the rest under a collapsible block
    await set_tab(pg, 2)
    await pg.evaluate("(() => { const a = document.querySelector('.adv-toggle'); if (a.getAttribute('aria-expanded') === 'true') a.click(); })()"); await pg.wait_for_timeout(200)   # a field error in the previous test had expanded the block
    r = await pg.evaluate("""() => { const q = (s) => document.querySelector(s), adv = q('.adv-toggle'), vis = (e) => e && e.offsetParent !== null;
      return { label: q('.hotkey-label').textContent, labelVis: vis(q('.hotkey-label')), capture: [...document.querySelectorAll('#main button')].filter(b => b.textContent.includes('Przechwyć')).length,
        mode: vis(q('[data-field=hotkey_mode] .segmented')), method: vis(q('[data-field=hotkey_backend] select')), advText: adv.textContent.trim(), exp: adv.getAttribute('aria-expanded'), ctl: adv.getAttribute('aria-controls') === q('.adv-body').id,
        hiddenRows: [...document.querySelectorAll('.adv-body .setting-row')].every(x => !vis(x)), micOut: !q('.adv-body [data-field=audio_device]') }; }""")
    check('ustawienia deck: skrot widoczny (hotkey_label z rdzenia), tryb i metoda widoczne, "Zaawansowane nagrywanie ▾" zwiniete (aria-expanded=false), bez Przechwyc',
          r['label'] == 'Ctrl + Alt + Space' and r['labelVis'] and r['capture'] == 0 and r['mode'] and r['method'] and r['advText'].startswith('Zaawansowane nagrywanie') and r['advText'].endswith('▾') and r['exp'] == 'false' and r['ctl'] and r['hiddenRows'] and r['micOut'], r)
    await deck_fit(pg, 'ustawienia-skrot-zwiniete', problems)
    await pg.evaluate("Bridge.setConfig({ hotkey_backend: 'pad' })"); await pg.focus('[data-field=hotkey_backend] select')
    await pg.evaluate("(() => { const s = document.querySelector('[data-field=hotkey_backend] select'); s.value = 'pad'; s.dispatchEvent(new Event('change', { bubbles: true })); })()"); await pg.wait_for_timeout(300)
    check('ustawienia deck: etykieta skrotu odswieza sie po zmianie metody (pad -> kombinacja z rdzenia)', 'View + Menu na padzie' in await pg.evaluate("document.querySelector('.hotkey-label').textContent"), await pg.evaluate("document.querySelector('.hotkey-label').textContent"))
    await pg.focus('.adv-toggle'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("""() => { const adv = document.querySelector('.adv-toggle'), rows = [...document.querySelectorAll('.adv-body .setting-row')]; return [adv.getAttribute('aria-expanded'), adv.textContent.trim().endsWith('▴'), rows.length, rows.every(x => x.offsetParent !== null)]; }""")
    check('ustawienia deck: A na "Zaawansowane nagrywanie" rozwija blok (maks. dlugosc, odstep)', r == ['true', True, 2, True], r)
    await deck_pages(pg, 'ustawienia-skrot-rozwiniete', problems, '.deck-tabpanel:not([hidden])')
    # (a) gamepad reachability with the block expanded and a hint expanded
    await pg.focus('[data-field=hotkey_mode] .help-btn'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(150)
    await pg.focus('.deck-tab[aria-selected=true]')
    rb = await pg.evaluate(PAD_BFS, 4000)
    check('ustawienia deck: kazda kontrolka (w tym "?", mikrofon, zwijany blok) osiagalna strzalkami', 'error' not in rb and not rb['missing'] and rb['targets'] >= 30, rb)

    # (7) microphone: a row + a popup with a list, a meter and Testuj (Test)
    await set_tab(pg, 2)
    r = await pg.evaluate("""() => { const b = document.querySelector('[data-field=audio_device] .mic-btn'); return { text: b.textContent.trim(), aria: b.getAttribute('aria-label'), popup: b.getAttribute('aria-haspopup'), inGroup: !!b.closest('.deck-tabpanel') }; }""")
    check('mikrofon deck: wiersz "Mikrofon" pokazuje biezaca nazwe (domyslny mikrofon) i › , aria-label "Mikrofon: ..."', r['text'] == 'Domyślny mikrofon›' and r['aria'] == 'Mikrofon: Domyślny mikrofon' and r['popup'] == 'dialog', r)
    await pg.focus('[data-field=audio_device] .mic-btn'); await pg.keyboard.press('Enter'); await pg.wait_for_selector('.mic-picker'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("""() => { const d = document.querySelector('.mic-picker'), rc = d.getBoundingClientRect(), opts = [...d.querySelectorAll('.pad-option')];
      return { names: opts.map(o => o.textContent), sel: opts.filter(o => o.getAttribute('aria-selected') === 'true').map(o => o.textContent), meter: !!d.querySelector('[role=meter]'), test: !![...d.querySelectorAll('button')].find(x => x.textContent.trim() === 'Testuj'),
        center: Math.abs((rc.left + rc.right) / 2 - innerWidth / 2) < 2 && Math.abs((rc.top + rc.bottom) / 2 - innerHeight / 2) < 2, inside: rc.top >= 0 && rc.bottom <= innerHeight && rc.left >= 0 && rc.right <= innerWidth,
        focus: document.activeElement.textContent, picker: PadNav.state.picker && PadNav.state.picker.el === d }; }""")
    check('mikrofon deck: A otwiera okienko pośrodku (lista urzadzen z domyslnym, miernik, Testuj), fokus na wybranym, w oknie 1280x800',
          len(r['names']) >= 4 and r['names'][0] == 'Domyślny mikrofon' and 'Wbudowany mikrofon' in r['names'] and r['sel'] == ['Domyślny mikrofon'] and r['meter'] and r['test'] and r['center'] and r['inside'] and r['focus'] == 'Domyślny mikrofon' and r['picker'], r)
    await pg.keyboard.press('ArrowDown'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("""async () => ({ cfg: (await Bridge.getConfig()).audio_device, sel: [...document.querySelectorAll('.mic-picker .pad-option')].filter(o => o.getAttribute('aria-selected') === 'true').map(o => o.textContent),
      row: document.querySelector('[data-field=audio_device] .mic-btn').textContent.trim(), msg: document.querySelector('.mic-result').textContent, open: !!document.querySelector('.mic-picker') })""")
    check('mikrofon deck: A na urzadzeniu zapisuje audio_device (okienko zostaje do testu), wiersz pokazuje nazwe',
          r['cfg'].startswith('alsa_input.pci-') and r['sel'] == ['Wbudowany mikrofon'] and r['row'] == 'Wbudowany mikrofon›' and 'Wybrano' in r['msg'] and r['open'], r)
    await pg.focus('.mic-actions .btn-primary'); await pg.keyboard.press('Enter')
    ok_lvl = await until(pg, "parseFloat(document.querySelector('.mic-meter-fill').style.width) > 5", 3000)
    mv = await pg.evaluate("[document.querySelector('.mic-meter').getAttribute('aria-valuenow'), document.querySelector('.mic-actions .btn-primary').textContent.trim()]")
    done1 = await until(pg, "document.querySelector('.mic-result').textContent.includes('działa')", 5000)
    check('mikrofon deck: Testuj porusza miernik (aria-valuenow), po ttescie komunikat "Mikrofon dziala"', ok_lvl and int(mv[0]) > 0 and mv[1] == 'Słucham…' and done1, (ok_lvl, mv, done1))
    await pg.click('.mic-picker .pad-option >> text=Mikrofon bez sygnału'); await pg.wait_for_timeout(200)
    await pg.click('.mic-actions .btn-primary'); done2 = await until(pg, "document.querySelector('.mic-result').textContent.includes('Nie słychać')", 5000)
    check('mikrofon deck: urzadzenie bez sygnalu = komunikat "Nie slychac dzwieku"', done2, await pg.evaluate("document.querySelector('.mic-result').textContent"))
    await pg.screenshot(path=os.path.join(SHOTS or '/tmp', 'mikrofon.png')) if SHOTS else None
    await pg.keyboard.press('Escape'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("[!!document.querySelector('.mic-picker'), document.activeElement.className, PadNav.state.picker, document.querySelector('[data-field=audio_device] .mic-btn').textContent.trim()]")
    check('mikrofon deck: B zamyka okienko, fokus wraca na wiersz Mikrofon', r == [False, 'btn mic-btn', None, 'Mikrofon bez sygnału›'], r)
    await pg.keyboard.press('Enter'); await pg.wait_for_selector('.mic-picker'); await pg.click('.mic-picker .pad-option >> nth=0'); await pg.wait_for_timeout(200)
    await pg.click('.mic-actions .btn >> text=Gotowe'); await pg.wait_for_timeout(200)
    check('mikrofon deck: "Domyslny mikrofon" czysci audio_device (null), przycisk Gotowe zamyka', await pg.evaluate("Bridge.getConfig().then(c => c.audio_device)") is None and not await pg.query_selector('.mic-picker'))
    check('ustawienia deck: brak bledow JS (grupy, "?", stan zapisu, klucze, mikrofon)', not pg.errs, pg.errs)
    # without caps.audio (Tauri without the list/meter commands): an ordinary text field with the on-screen keyboard and validation
    await pg.evaluate("Bridge.caps.audio = false; App.show('settings', false)"); await pg.wait_for_selector('.deck-tab'); await pg.wait_for_timeout(400); await set_tab(pg, 2)
    r = await pg.evaluate("""() => { const row = document.querySelector('[data-field=audio_device]'), i = row.querySelector('input'); return { input: !!i, ph: i && i.placeholder, btn: !!row.querySelector('.mic-btn'), val: i && i.value, ro: i && i.readOnly }; }""")
    check('mikrofon deck bez caps: wiersz Mikrofon = pole tekstowe z placeholderem "Domyslny mikrofon", bez listy i miernika', r == {'input': True, 'ph': 'Domyślny mikrofon', 'btn': False, 'val': '', 'ro': False}, r)
    await pg.focus('[data-field=audio_device] input'); await pg.evaluate("PadNav.dispatch('activate', 'test')"); await pg.wait_for_timeout(200)
    kb = await pg.evaluate("[Keyboard.isOpen(), Keyboard.element().closest('[data-field]').dataset.field]")
    await pg.keyboard.type('tee:null,|x'); await pg.keyboard.press('Escape'); await pg.wait_for_timeout(300)
    bad = await pg.evaluate("[document.querySelector('[data-field=audio_device] .field-error').textContent, document.querySelector('.save-state').textContent]")
    await pg.fill('[data-field=audio_device] input', 'hw:CARD=PCH,DEV=0'); await pg.dispatch_event('[data-field=audio_device] input', 'change'); await pg.wait_for_timeout(250)
    good = await pg.evaluate("Bridge.getConfig().then(c => [c.audio_device, document.querySelector('.save-state').textContent])")
    check('mikrofon deck bez caps: A otwiera klawiature ekranowa, walidacja isSafeAudioDevice (komunikat pod polem i w naglowku), poprawna wartosc zapisana',
          kb == [True, 'audio_device'] and 'ALSA' in bad[0] and bad[1].startswith('✕ 1 pole') and good[0] == 'hw:CARD=PCH,DEV=0' and good[1].startswith('✓'), (kb, bad, good))
    await ctx.close()

    # desktop unchanged: cards as before, passwords as fields, hints visible, audio_device in the shortcut card, no "?" and no state in the header
    ctx, pg = await deck_page(b, 'settings', query='?ui=desktop'); await pg.wait_for_selector('.form-section'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("""() => ({ titles: [...document.querySelectorAll('.form-section .section-title')].map(x => x.textContent), tabs: document.querySelectorAll('.deck-tab, .deck-paged').length, help: document.querySelectorAll('.help-btn').length,
      state: document.querySelectorAll('.save-state').length, hintVisible: document.querySelector('[data-field=speaches_url] small').offsetParent !== null, pw: [...document.querySelectorAll('input[type=password]')].length,
      secretBtn: [...document.querySelectorAll('[data-field=llm_api_key] .btn')].map(b => b.textContent.trim()), chips: [...document.querySelectorAll('[data-field=llm_api_key] .chip')].length,
      mic: (() => { const e = document.querySelector('[data-field=audio_device]'); return e && e.querySelector('input') && e.closest('.form-section').querySelector('.section-title').textContent; })(),
      capture: !![...document.querySelectorAll('.btn')].find(b => b.textContent.includes('Przechwyć')), adv: document.querySelectorAll('.adv-toggle, .sub-title, .info-row').length,
      extraHotkey: !!document.querySelector('[data-field=hotkey_label]') })""")
    check('ustawienia desktop bez zmian: 7 kart z dotychczasowymi tytulami, bez zakladek/"?"/stanu w naglowku, podpowiedzi widoczne, hasla jako pola, Przechwyc, audio_device w karcie skrotu',
          r['titles'] == ['Wygląd', 'Serwer rozpoznawania mowy', 'Skrót i nagrywanie', 'Poprawianie tekstu (LLM)', 'Przetwarzanie tekstu', 'Wklejanie i sygnalizacja', 'Dodatkowe']
          and r['tabs'] == 0 and r['help'] == 0 and r['state'] == 0 and r['hintVisible'] and r['pw'] == 2 and r['secretBtn'] == ['Usuń klucz'] and r['chips'] == 0 and r['mic'] == 'Skrót i nagrywanie' and r['capture'] and r['adv'] == 0, r)
    check('ustawienia desktop: brak bledow JS', not pg.errs, pg.errs); await ctx.close()


# ---------- Modes on the Deck (TASK-66.4): tabs, tiles, a two-column editor ----------
async def deck_modes_tests(b, problems):
    ctx, pg = await deck_page(b, 'modes'); await pg.wait_for_selector('.mode-tile')
    rc = "(s) => { const r = document.querySelector(s).getBoundingClientRect(); return { l: r.left, t: r.top, r: r.right, b: r.bottom, w: r.width, h: r.height, cy: (r.top + r.bottom) / 2 }; }"
    await deck_fit(pg, 'tryby-kafle', problems)
    # (1) toggle in the header next to "Nowy tryb" (New mode), without a feature-description card
    sw, nb, tl = await pg.evaluate(rc, '.modes-head #gate-modes'), await pg.evaluate(rc, '.modes-head .btn-primary'), await pg.evaluate(rc, '.modes-head .deck-tablist')
    r = await pg.evaluate("""() => ({ role: document.getElementById('gate-modes').getAttribute('role'), checked: document.getElementById('gate-modes').getAttribute('aria-checked'), label: !!document.querySelector('.modes-head .switch-inline .label') && document.querySelector('.modes-head .switch-inline .label').textContent,
      cards: document.querySelectorAll('.feature-head').length - document.querySelectorAll('.deck-tabpanel[hidden] .feature-head').length, gates: document.querySelectorAll('.deck-tabpanel:not([hidden]) .feature-gate').length,
      summaryVisible: [...document.querySelectorAll('.feature-summary')].some(e => e.offsetParent !== null && e.offsetHeight > 2), btn: document.querySelector('.modes-head .btn-primary').textContent.trim() })""")
    check('tryby deck: przelacznik "Wlasne tryby" w naglowku obok "Nowy tryb" (jeden wiersz), bez karty z opisem funkcji',
          r['role'] == 'switch' and r['checked'] == 'true' and r['label'] == 'Własne tryby' and r['btn'] == 'Nowy tryb' and abs(sw['cy'] - nb['cy']) < 6 and sw['r'] < nb['l'] and tl['r'] < sw['l'] and r['gates'] == 0 and not r['summaryVisible'], (r, sw, nb))
    # (2) tiles: 2 per row, information only
    r = await pg.evaluate("""() => { const t = [...document.querySelectorAll('.mode-tile')], tops = [...new Set(t.map(x => Math.round(x.getBoundingClientRect().top)))];
      return { n: t.length, rows: tops.length, perRow: tops.map(y => t.filter(x => Math.round(x.getBoundingClientRect().top) === y).length), tag: [...new Set(t.map(x => x.tagName))],
        inner: document.querySelectorAll('.mode-tile button, .mode-tile .switch, .mode-tile input, .mode-tile select, .mode-tile [role=switch]').length, reorder: document.querySelectorAll('.reorder, .order-slot').length,
        setDef: [...document.querySelectorAll('#main button')].filter(x => x.textContent.includes('Ustaw jako domyślny')).length, edit: [...document.querySelectorAll('#main button')].filter(x => x.textContent.trim() === 'Edytuj').length,
        badge: [...document.querySelectorAll('.mode-tile .badge')].map(x => x.closest('.mode-tile').id + ':' + x.textContent), def: document.querySelectorAll('.mode-tile.is-default').length,
        first: t[0].textContent, hasIcon: !!t[0].querySelector('.mode-icon'), llm: t.map(x => x.querySelector('.chip').textContent), lang: t[2].textContent.includes('Język: pl'), out: t[2].textContent.includes('Zapisz do pliku') }; }""")
    check('tryby deck: kafle 2 w rzedzie, kazdy to przycisk bez przyciskow/przelacznikow w srodku (wyjscie, LLM, jezyk, nazwa, ikona, znacznik domyslnego)',
          r['n'] == 6 and r['rows'] == 3 and r['perRow'] == [2, 2, 2] and r['tag'] == ['BUTTON'] and r['inner'] == 0 and r['reorder'] == 0 and r['setDef'] == 0 and r['edit'] == 0
          and r['badge'] == ['edit-wklej:Domyślny'] and r['def'] == 1 and r['hasIcon'] and r['llm'][:2] == ['LLM: włączony', 'LLM: wyłączony'] and r['lang'] and r['out'], r)
    # A on a tile = the editor (gamepad: PadNav.dispatch('activate'))
    await pg.focus('#edit-email'); await pg.evaluate("PadNav.dispatch('activate', 'test')"); await pg.wait_for_selector('.editor-cols'); await pg.wait_for_timeout(250)
    r = await pg.evaluate("[document.activeElement.tagName, document.querySelector('.screen-title').textContent]")
    check('tryby deck: A na kaflu otwiera edytor tego trybu (fokus na nazwie)', r == ['INPUT', 'Edycja trybu: E-mail'], r)
    # (5)(6) two-column editor that fits in 1280x800 without scrolling
    await deck_fit(pg, 'tryby-edytor', problems)
    r = await pg.evaluate("""() => { const q = (s) => document.querySelector(s), L = q('.editor-left'), R = q('.editor-right'), lr = L.getBoundingClientRect(), rr = R.getBoundingClientRect();
      const inL = (s) => !!L.querySelector(s), inR = (s) => !!R.querySelector(s), pages = q('.deck-paged').dataset.pages, vis = (e) => e && e.offsetParent !== null;
      const picks = [...R.querySelectorAll('.icon-pick')], idp = R.querySelector('[data-field=id]');
      return { two: lr.right <= rr.left && Math.abs(lr.top - rr.top) < 4, pages: pages,
        left: ['[data-field=name]', '[data-field=output]', '[data-field=language]'].map(s => inL(s)), leftNo: ['[data-field=icon]', '[data-field=enhance]', '[data-field=llm_prompt]', '#set-default', '.badge'].map(s => inL(s)),
        right: ['[data-field=icon]', '[data-field=enhance] [role=switch]', '[data-field=llm_prompt] textarea', '.editor-live', '[data-field=id]'].map(s => inR(s)),
        picks: picks.length, radio: picks.every(x => x.getAttribute('role') === 'radio'), sel: picks.filter(x => x.getAttribute('aria-checked') === 'true').map(x => x.textContent), iconText: !!q('.icon-input') || !!q('[data-field=icon] input[type=text]'),
        idSmall: parseFloat(getComputedStyle(idp.querySelector('.id-print')).fontSize) <= 15 && idp.textContent.includes('email'), idInput: !!q('[data-field=id] input:not([type=hidden])'),
        def: !!q('#set-default'), order: !!q('.order-slot') && vis(q('.order-slot')), fit: q('.deck-paged .deck-view').scrollHeight <= q('.deck-paged .deck-view').clientHeight + 1,
        textInputsLeft: [...L.querySelectorAll('input:not([type=hidden])')].length }; }""")
    check('tryby deck: edytor w dwoch kolumnach (lewa: nazwa, wyjscie, cel, jezyk; prawa: ikona, LLM, prompt, domyslny, kolejnosc; id drobnym drukiem), jedna strona',
          r['two'] and r['pages'] == '1' and all(r['left']) and not any(r['leftNo']) and all(r['right']) and r['idSmall'] and not r['idInput'] and r['def'] and r['order'] and r['fit'], r)
    check('tryby deck: ikona = tylko 10 gotowych (siatka, bez pola tekstowego), wybrana oznaczona', r['picks'] == 10 and r['radio'] and r['sel'] == ['✉️'] and not r['iconText'], r)
    # icon change + LLM + save
    await pg.click('.icon-pick >> nth=4'); await pg.click('[data-field=enhance] [role=switch]'); await pg.wait_for_timeout(100)
    r = await pg.evaluate("[document.querySelector('[data-field=llm_prompt]').hidden, document.querySelectorAll('.icon-pick[aria-checked=true]').length, document.querySelector('.icon-pick[aria-checked=true]').textContent]")
    await deck_fit(pg, 'tryby-edytor-bez-promptu', problems)
    await pg.click('.deck-paged > .form-actions .btn-primary'); await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(150)
    m = await pg.evaluate("Bridge.listModes().then(f => f.modes.find(x => x.id === 'email'))")
    check('tryby deck: edytor zapisuje ikone i przelacznik LLM (prompt chowa sie przy wylaczonym)', r == [True, 1, '🌍'] and m['icon'] == '🌍' and m['enhance'] is False and 'llm_prompt' not in m, (r, m))
    # (3) default and order: only in the editor, immediately
    await pg.click('#edit-esperanto'); await pg.wait_for_selector('.editor-cols'); await pg.wait_for_timeout(200)
    o0 = await pg.evaluate("Bridge.listModes().then(f => f.modes.map(x => x.id).join(','))")
    await pg.click('.order-slot [aria-label^="Przesuń wyżej"]'); await pg.wait_for_timeout(150)
    o1 = await pg.evaluate("Bridge.listModes().then(f => f.modes.map(x => x.id).join(','))")
    await pg.click('#set-default'); await pg.wait_for_timeout(150)
    r = await pg.evaluate("""() => ({ def: document.querySelector('.editor-live .badge') && document.querySelector('.editor-live .badge').textContent, btn: !!document.getElementById('set-default'), foc: document.activeElement.tagName + '.' + (document.activeElement.getAttribute('aria-label') || '').slice(0, 14) })""")
    d = await pg.evaluate("Bridge.listModes().then(f => f.default_mode)")
    check('tryby deck: "Ustaw jako domyslny" i kolejnosc dzialaja w edytorze od razu (znacznik w miejscu przycisku, fokus nie ginie)',
          o1.split(',').index('esperanto') == o0.split(',').index('esperanto') - 1 and d == 'esperanto' and r['def'] == 'Domyślny' and not r['btn'] and r['foc'] != 'BODY.', (o0, o1, d, r))
    await pg.keyboard.press('Escape'); await pg.wait_for_selector('.mode-tile')
    r = await pg.evaluate("[...document.querySelectorAll('.mode-tile')].map(x => x.id + (x.classList.contains('is-default') ? '*' : '')).slice(0, 6).join(',')")
    check('tryby deck: lista odzwierciedla nowa kolejnosc i domyslny (kafle bez akcji)', r == 'edit-wklej,edit-schowek,edit-notatki,edit-esperanto*,edit-email,edit-dziennik', r)
    # on-screen keyboard on the editor's text field (A)
    await pg.click('#edit-wklej'); await pg.wait_for_selector('.editor-cols'); await pg.wait_for_timeout(200)
    await pg.evaluate("document.querySelector('[data-field=language] input').focus()"); await pg.evaluate("PadNav.dispatch('activate', 'test')"); await pg.wait_for_timeout(150)
    o = await pg.evaluate("[Keyboard.isOpen(), Keyboard.element() === document.querySelector('[data-field=language] input')]")
    await pg.evaluate("PadNav.dispatch('back', 'test')"); await pg.wait_for_timeout(100)
    c = await pg.evaluate("Keyboard.isOpen()")
    check('tryby deck: A na polu tekstowym edytora otwiera wspolna klawiature ekranowa (B zamyka)', o == [True, True] and c is False, (o, c))
    await pg.keyboard.press('Escape'); await pg.wait_for_selector('.mode-tile')
    # new mode: id from the name in small print, without the "domyslny" (default)/order actions
    await pg.click('.modes-head .btn-primary'); await pg.wait_for_selector('.editor-cols'); await pg.wait_for_timeout(200)
    await pg.fill('[data-field=name] input', 'Mój Dziennik żółć'); await pg.wait_for_timeout(80)
    r = await pg.evaluate("[document.querySelector('.id-print').textContent, !!document.querySelector('#set-default'), !!document.querySelector('.order-slot'), document.querySelectorAll('.icon-pick[aria-checked=true]').length]")
    check('tryby deck: nowy tryb - id z nazwy w drobnym druku, bez akcji domyslny/kolejnosc, ikona domyslna zaznaczona', r == ['moj-dziennik-zolc', False, False, 1], r)
    await pg.select_option('[data-field=output] select', 'file'); await pg.wait_for_timeout(80)
    await deck_fit(pg, 'tryby-edytor-nowy-plik', problems)
    await pg.click('.deck-paged > .form-actions .btn-primary'); await pg.wait_for_timeout(120)
    r = await pg.evaluate("[!!document.querySelector('[data-field=save_target] .field-error'), document.querySelector('.editor-cols') !== null]")
    check('tryby deck: blad pola (cel zapisu) widoczny w kolumnie, edytor miesci sie', r == [True, True], r)
    await deck_fit(pg, 'tryby-edytor-blad', problems)
    await pg.keyboard.press('Escape'); await pg.wait_for_selector('.mode-tile')
    # (4) tabs Tryby | Cele zapisu (Modes | Save targets); <-/-> on the bar
    r = await pg.evaluate("""() => ({ tabs: [...document.querySelectorAll('.modes-head .deck-tab')].map(x => x.textContent), sel: [...document.querySelectorAll('.modes-head .deck-tab')].map(x => x.getAttribute('aria-selected')),
      orient: document.querySelector('.deck-tablist').getAttribute('aria-orientation'), hidden: [...document.querySelectorAll('.deck-tabpanel')].map(x => x.hidden) })""")
    check('tryby deck: pasek zakladek Tryby | Cele zapisu | Slownik (poziomy, w naglowku)', r == {'tabs': ['Tryby', 'Cele zapisu', 'Słownik'], 'sel': ['true', 'false', 'false'], 'orient': 'horizontal', 'hidden': [False, True, True]}, r)
    await pg.evaluate("document.querySelector('.deck-tab[aria-selected=true]').focus()")
    await pg.keyboard.press('ArrowRight'); await pg.wait_for_timeout(250)
    r = await pg.evaluate("""() => ({ foc: document.activeElement.textContent, sel: [...document.querySelectorAll('.deck-tab')].map(x => x.getAttribute('aria-selected')), hidden: [...document.querySelectorAll('.deck-tabpanel')].map(x => x.hidden),
      cele: document.querySelectorAll('.deck-tabpanel:not([hidden]) #edit-t-obsidian-inbox').length, tiles: document.querySelectorAll('.mode-tile').length, newBtn: !!document.querySelector('.modes-head .btn-primary') })""")
    await deck_fit(pg, 'tryby-cele-zapisu', problems)
    await pg.keyboard.press('ArrowLeft'); await pg.wait_for_timeout(250)
    r2 = await pg.evaluate("[document.activeElement.textContent, [...document.querySelectorAll('.deck-tab')].map(x => x.getAttribute('aria-selected')), [...document.querySelectorAll('.deck-tabpanel')].map(x => x.hidden)]")
    check('tryby deck: strzalka w prawo na pasku zakladek wlacza Cele zapisu, w lewo wraca (fokus zostaje na pasku)',
          r['foc'] == 'Cele zapisu' and r['sel'] == ['false', 'true', 'false'] and r['hidden'] == [True, False, True] and r['cele'] == 1 and r2 == ['Tryby', ['true', 'false', 'false'], [False, True, True]], (r, r2))
    # the tab bar = the first focus row: after entering the screen focus is on the selected tab; L2/R2 and L1/R1 keep their functions
    await pg.evaluate("App.show('start', false)"); await pg.wait_for_timeout(300); await pg.evaluate("App.show('modes', false)"); await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(500)
    r = await pg.evaluate("[document.activeElement.className, document.activeElement.getAttribute('aria-selected'), !document.querySelector('.pad-legend')]")
    check('tryby deck: po wejsciu na ekran fokus na pasku zakladek (pierwszy wiersz), bez legendy na dole okna', 'deck-tab' in r[0] and r[1] == 'true' and r[2], r)
    # the third tab = appending a section
    r = await pg.evaluate("""() => { const mk = (n) => UI.h('div', { class: 'screen-body' }, UI.h('p', { text: n })); const t = Deck.tabs([mk('a'), mk('b'), mk('c')], { horizontal: true, titles: ['A', 'B', 'C'], key: 'probe' });
      document.body.appendChild(t.el); const o = { n: t.tabs.length, titles: t.tabs.map(x => x.textContent), h: t.list.classList.contains('is-h') }; t.select(2); o.sel = t.selected; t.el.remove(); return o; }""")
    check('deck: Deck.tabs poziome przyjmuje dowolna liczbe zakladek (trzecia = dopisanie sekcji)', r == {'n': 3, 'titles': ['A', 'B', 'C'], 'h': True, 'sel': 2}, r)
    # Modes disabled: only the title and the toggle, data stays
    await pg.click('#gate-modes'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("""() => ({ tabs: document.querySelectorAll('.deck-tab').length, tiles: document.querySelectorAll('.mode-tile').length, nb: !!document.querySelector('.modes-head .btn-primary'), foc: document.activeElement.id, checked: document.getElementById('gate-modes').getAttribute('aria-checked'),
      title: document.querySelector('#modes-h').offsetHeight > 10, note: document.querySelector('.empty').textContent, flag: localStorage.getItem('diktilo.feature.modes') })""")
    await deck_fit(pg, 'tryby-wylaczone', problems)
    n = await pg.evaluate("Bridge.listModes().then(f => f.modes.length + ',' + f.targets.length)")
    check('tryby deck: wylaczenie przelacznikiem - bez zakladek, kafli i "Nowy tryb", tytul i notka, fokus na przelaczniku, dane zostaja',
          r == {'tabs': 0, 'tiles': 0, 'nb': False, 'foc': 'gate-modes', 'checked': 'false', 'title': True, 'note': 'Wyłączone — ustawienia zachowane', 'flag': '0'} and n == '6,3', (r, n))
    await pg.click('#gate-modes'); await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(150)
    check('tryby deck: ponowne wlaczenie przywraca zakladki i kafle', await pg.evaluate("document.querySelectorAll('.mode-tile').length") == 6 and await pg.evaluate("document.activeElement.id") == 'gate-modes')
    # save targets: the switch stays (TASK-63.3), the target editor returns to the Cele zapisu (Save targets) tab
    await pg.click('.deck-tab >> nth=1'); await pg.wait_for_timeout(200)
    await pg.click('#gate-targets'); await pg.wait_for_timeout(120)
    off = await pg.evaluate("[document.getElementById('gate-targets').getAttribute('aria-checked'), localStorage.getItem('diktilo.feature.saveTargets'), [...document.querySelectorAll('.deck-tabpanel:not([hidden]) ul.list > li')].filter(x => x.offsetParent !== null).length]")
    await pg.click('#gate-targets'); await pg.wait_for_timeout(120)
    await pg.click('#edit-t-webhook'); await pg.wait_for_selector('.deck-paged .setting-row'); await deck_pages(pg, 'tryby-cel', problems)
    await pg.keyboard.press('Escape'); await pg.wait_for_selector('.deck-tab'); await pg.wait_for_timeout(250)
    r = await pg.evaluate("[document.querySelector('.deck-tab[aria-selected=true]').textContent, document.activeElement.id]")
    check('tryby deck: cele zapisu - wylacznik dziala, edytor celu wraca na zakladke Cele zapisu z fokusem na wierszu', off == ['false', '0', 0] and r == ['Cele zapisu', 'edit-t-webhook'], (off, r))
    await pg.click('.deck-tab >> nth=0')
    # many modes: tile pages, focus on a tile from a later page switches the page
    await pg.evaluate("""async () => { for (let i = 0; i < 10; i++) await Bridge.addMode({ id: 'x' + i, name: 'Tryb próbny ' + i, icon: '📋', output: 'paste', enhance: i % 2 === 0, language: i % 3 ? 'pl' : null }); App.show('modes', false); }""")
    await pg.wait_for_selector('#edit-x9'); await pg.wait_for_timeout(300)
    n = await deck_pages(pg, 'tryby-wiele', problems, '.deck-tabpanel:not([hidden])')
    await pg.evaluate("document.getElementById('edit-x9').focus()"); await pg.wait_for_timeout(200)
    r = await pg.evaluate("[document.querySelector('.deck-tabpanel:not([hidden]) .deck-paged').dataset.page, document.querySelector('.deck-tabpanel:not([hidden]) .deck-paged').dataset.pages]")
    check('tryby deck: wiele trybow = strony kafli (>= 2), fokus na ostatnim kaflu przelacza na ostatnia strone', n >= 2 and r[0] == r[1] == str(n), (n, r))
    check('tryby deck: brak bledow JS', not pg.errs, pg.errs); await ctx.close()
    # desktop unchanged: cards with buttons, a gate with a description, no tabs and tiles
    ctx, pg = await deck_page(b, 'modes', query=''); await pg.wait_for_selector('article.mode-card')
    r = await pg.evaluate("""() => ({ cards: document.querySelectorAll('article.mode-card').length, tiles: document.querySelectorAll('.mode-tile, .deck-tab, .editor-cols').length, gate: document.querySelector('#gate-modes').closest('.feature-gate') !== null,
      summary: document.querySelector('.feature-summary').textContent.includes('skrót klawiszowy'), btns: [...document.querySelectorAll('article.mode-card')[1].querySelectorAll('button')].map(x => x.textContent.trim() || x.getAttribute('aria-label')),
      newBtn: document.querySelector('.screen-header .btn-primary').textContent.trim(), sw: document.querySelectorAll('article.mode-card .switch').length, grid: getComputedStyle(document.querySelector('.modes-grid')).gridTemplateColumns.split(' ').length })""")
    await pg.click('article.mode-card >> nth=1 >> text=Edytuj'); await pg.wait_for_selector('.setting-row')
    e = await pg.evaluate("[!!document.querySelector('.icon-input'), document.querySelectorAll('.icon-pick').length, !!document.querySelector('[data-field=id] input'), !!document.querySelector('.editor-cols'), !!document.querySelector('#set-default')]")
    check('tryby: desktop bez zmian (karty z przelacznikiem LLM, Edytuj, domyslny i kolejnoscia; bramka z opisem; edytor jednokolumnowy z polem ikony)',
          r['cards'] == 6 and r['tiles'] == 0 and r['gate'] and r['summary'] and r['btns'][1:4] == ['Edytuj', 'Ustaw jako domyślny', 'Przesuń wyżej: Tylko schowek'] and r['newBtn'] == 'Nowy tryb' and r['sw'] == 6 and r['grid'] == 2
          and e == [True, 10, True, False, False], (r, e))
    check('tryby: desktop - brak bledow JS', not pg.errs, pg.errs); await ctx.close()

# ---------- Start on the Deck (TASK-66.1): two columns, a card in one row, the recent list at full height ----------
START_GEOM = """() => { const q = (s) => document.querySelector(s), r = (el) => el.getBoundingClientRect(), vis = (el) => !!el && el.offsetParent !== null && el.offsetHeight > 0;
  const main = q('.start-main'), recent = q('.start-recent'), list = q('.start-recent .list'), card = q('.recorder'), btn = q('#rec-btn'), st = q('.rec-state'), area = r(q('#main'));
  const titles = [...document.querySelectorAll('.start-recent .row-title')], first = titles[0], lh = parseFloat(getComputedStyle(first).lineHeight);
  const old = first.textContent; first.textContent = 'Bardzo długi wpis do sprawdzenia dwóch linii. '.repeat(20);
  const clamp = [first.clientHeight, first.scrollHeight, lh]; first.textContent = old;
  return {
    cols: r(main).right <= r(recent).left + 1 && r(btn).right <= r(recent).left, listH: Math.round(r(list).height), areaH: Math.round(area.height - 34),
    recentTop: Math.round(r(recent).top - area.top), recentBottom: Math.round(area.bottom - r(recent).bottom), aboveHint: !q('.sciag-hint') || r(recent).bottom <= r(q('.sciag-hint')).top,
    hero: [...q('.hero').children].map((e) => e.tagName), heroText: q('#start-h').textContent, heroP: !!q('.hero p'), perf: !!q('.hero hr'),
    stats: document.querySelectorAll('.start-stats, .stat-value').length,
    rows: document.querySelectorAll('.start-recent .row').length, chips: document.querySelectorAll('.start-recent .row .chip').length,
    maxTitle: Math.max(...titles.map((e) => e.clientHeight)), lh: lh, clamp: clamp,
    oneRow: Math.abs((r(btn).top + r(btn).height / 2) - (r(st).top + r(st).height / 2)) < 6 && r(card).height < 130,
    live: vis(q('.live-text')), wave: vis(q('.wave')), liveBox: vis(q('.rec-live')),
    hint: !q('.start-main .shortcut-hint') && !vis(q('.shortcut-hint')),
    err: vis(q('.start-error')), btnH: Math.round(r(btn).height) }; }"""

async def start_deck_tests(b):
    problems = []
    ctx, pg = await deck_page(b, 'start'); await pg.wait_for_selector('.start-recent .row')
    g = await pg.evaluate(START_GEOM)
    check('start deck: dwie kolumny, lista ostatnich po prawej na cala wysokosc (nad podpisem sciagawki)', g['cols'] and g['listH'] >= 0.85 * g['areaH'] and g['recentTop'] <= 30 and g['recentBottom'] <= 36 and g['aboveHint'], g)   # 32 px for the caption „≡ przytrzymane: skróty” ("≡ held: shortcuts") (css/sciagawka.css)
    check('start deck: naglowek = samo zdanie (bez wstepu i perforacji)', g['hero'] == ['H2'] and g['heroText'].startswith('Dziś podyktowano') and not g['heroP'] and not g['perf'], g)
    check('start deck: brak statystyk', g['stats'] == 0, g)
    check('start deck: 4 wiersze po 2 linie, bez chipa trybu', g['rows'] == 4 and g['chips'] == 0 and g['maxTitle'] <= 2 * g['lh'] + 1
          and abs(g['clamp'][0] - 2 * g['lh']) <= 1 and g['clamp'][1] > g['clamp'][0], g)
    check('start deck: karta nagrywania w jednym wierszu, duzy przycisk, bez podpowiedzi skrotu pod karta (jest w sciagawce)', g['oneRow'] and g['btnH'] >= 60 and g['hint'], g)
    check('start deck: tekst na zywo i fala dopiero podczas nagrywania, brak bledu na starcie', not g['live'] and not g['wave'] and not g['liveBox'] and not g['err'], g)
    await deck_fit(pg, 'start-deck-idle', problems)
    await pg.click('#rec-btn'); await pg.wait_for_timeout(1100)
    g2 = await pg.evaluate(START_GEOM)
    check('start deck: w trakcie nagrywania widac tekst na zywo i fale, przycisk Zakoncz', g2['live'] and g2['wave'] and g2['liveBox'] and await pg.evaluate("document.querySelector('#rec-btn').textContent.trim()") == 'Zakończ', g2)
    await deck_fit(pg, 'start-deck-nagrywanie', problems)
    await pg.click('#rec-btn'); ok = await until(pg, "document.querySelector('.rec-live').hidden === true", 3000)
    check('start deck: po zakonczeniu nagrania tekst na zywo znika (wynik trafia na liste)', ok)
    # error = a separate card, not inside the recording card, no toast; a new recording clears the error
    await pg.evaluate("window.MockBackend.simulate('error')")
    ok = await until(pg, "!!document.querySelector('.start-error') && !document.querySelector('.start-error').hidden", 5000)
    e = await pg.evaluate("""() => { const q = (s) => document.querySelector(s), c = q('.start-error'); return { text: c.textContent, inRec: !!c.closest('.recorder'), live: q('.live-text').textContent, toasts: document.querySelectorAll('#toasts .toast').length,
      belowRec: c.getBoundingClientRect().top >= q('.recorder').getBoundingClientRect().bottom, role: c.getAttribute('role') }; }""")
    check('start deck: blad jako osobna karta pod karta nagrywania (nie w niej, bez toastu)', ok and e['text'].startswith('Nie udało się połączyć') and not e['inRec'] and e['belowRec'] and e['toasts'] == 0
          and 'Nie udało' not in e['live'] and e['role'] == 'alert', e)
    await deck_fit(pg, 'start-deck-blad', problems)
    await pg.wait_for_timeout(4700)
    still = await pg.evaluate("!document.querySelector('.start-error').hidden")
    await pg.click('#rec-btn'); await pg.wait_for_timeout(150)
    gone = await pg.evaluate("document.querySelector('.start-error').hidden")
    check('start deck: blad zostaje po powrocie do idle, znika przy nowym nagraniu', still and gone, (still, gone))
    await pg.click('#rec-btn')
    check('start deck: brak bledow JS', not pg.errs, pg.errs); await ctx.close()
    # service state: only in the sidebar and the banner, no duplicate in the Start card (not running -> banner, no .svc-hint in the card)
    ctx, pg = await deck_page(b, 'start', query='?ui=deck&service=stopped')
    r = await pg.evaluate("""() => { const vis = (el) => !!el && el.offsetParent !== null && el.offsetHeight > 0, q = (s) => document.querySelector(s);
      return { banner: vis(q('#svc-banner')), hint: vis(q('.svc-hint')), slot: q('#status-slot').textContent.trim(), cardText: q('.recorder').textContent }; }""")
    check('start deck: usluga stoi -> baner i slowo w pasku, bez duplikatu w karcie (.svc-hint)', r['banner'] and not r['hint'] and r['slot'] == 'Wyłączona' and 'Uruchom' not in r['cardText'], r)
    await deck_fit(pg, 'start-deck-usluga', problems); await ctx.close()
    # desktop unchanged: intro, perforation, 3 statistics, 5 rows with a chip, live text visible immediately
    ctx, pg = await deck_page(b, 'start', query='?ui=desktop'); await pg.wait_for_selector('.start-recent .row')
    r = await pg.evaluate("""() => { const q = (s) => document.querySelector(s), vis = (el) => !!el && el.offsetParent !== null && el.offsetHeight > 0;
      return { heroP: !!q('.hero p'), perf: !!q('.hero hr'), stats: document.querySelectorAll('.start-stats .stat-value').length, rows: document.querySelectorAll('.start-recent .row').length,
        chips: document.querySelectorAll('.start-recent .row .chip').length, live: vis(q('.live-text')), main: !!q('.start-main'), errCard: vis(q('.start-error')), liveBox: !!q('.rec-live'),
        chipInCard: !!q('.recorder #mode-chip'), hintInCard: !!q('.recorder .shortcut-hint') }; }""")
    check('start desktop: uklad bez zmian (wstep, 3 statystyki, 5 wierszy z chipem, podglad na zywo)', r == {'heroP': True, 'perf': True, 'stats': 3, 'rows': 5, 'chips': 5, 'live': True, 'main': False, 'errCard': False, 'liveBox': False, 'chipInCard': True, 'hintInCard': True}, r)
    await ctx.close()
    check('start deck: Start miesci sie w 1280x800 bez przewijania (idle, nagrywanie, blad, usluga)', not problems, problems)

# ---------- the diktilo.service service (TASK-65.1/65.4): the window as the service interface ----------
SVC_SHOTS = os.environ.get('DIKTILO_SVC_SHOTS')
SVC_STATE = """() => { const q = (s) => document.querySelector(s), vis = (el) => !!el && el.offsetParent !== null;
  return { slot: ((q('#status-slot').textContent || '') + ' ' + (q('#status-slot').title || '') + ' ' + ((q('#svc-banner') || {}).textContent || '')).trim(), svc: q('#status-slot').dataset.service || '', label: q('.rec-state').textContent,
    rec: vis(q('#rec-btn')), start: vis(q('#svc-start')), hint: vis(q('.svc-hint')) ? q('.svc-hint').textContent : '' }; }"""
async def svc_shot(pg, name):
    if SVC_SHOTS: os.makedirs(SVC_SHOTS, exist_ok=True); await pg.screenshot(path=os.path.join(SVC_SHOTS, name + '.png'))

async def service_tests(b):
    problems = []
    # without the flag: a window with its own daemon, the service bar empty, desktop as before
    ctx, pg = await deck_page(b, 'start', query='')
    r = await pg.evaluate(SVC_STATE)
    check('usluga: wlasny demon = pusty pasek, Nagrywaj jak dotad', r['slot'] == '' and r['rec'] and r['label'] == 'Gotowy', r); await ctx.close()
    for ui in ['desktop', 'deck']:
        q = '?ui=' + ui + '&service='
        # not running: a message + Uruchom usluge (Start the service), without "Gotowy" (Ready), Nagrywaj (Record) hidden with an explanation
        ctx, pg = await deck_page(b, 'start', query=q + 'stopped'); r = await pg.evaluate(SVC_STATE)
        check(f'usluga {ui}: nie dziala -> komunikat, przycisk, bez Gotowy', r['svc'] == 'stopped' and 'Usługa nie działa' in r['slot'] and r['start'] and not r['rec']
              and r['label'] == 'Usługa nie działa' and ('nie działa' in r['hint'] or ui == 'deck'), r)
        await svc_shot(pg, ui + '-1-nie-dziala')
        if ui == 'deck': await deck_fit(pg, 'usluga-nie-dziala', problems)
        await pg.click('#svc-start'); await pg.wait_for_timeout(150); r1 = await pg.evaluate(SVC_STATE)
        ok = await until(pg, "document.querySelector('#status-slot').dataset.service === 'running'", 4000); r2 = await pg.evaluate(SVC_STATE)
        check(f'usluga {ui}: Uruchom usluge -> uruchamiam -> dziala, Nagrywaj wraca', r1['svc'] == 'starting' and 'Uruchamiam' in r1['slot'] and ok and r2['rec'] and not r2['start']
              and r2['label'] == 'Usługa działa — czeka', (r1, r2))
        await svc_shot(pg, ui + '-2-dziala'); check(f'usluga {ui}: brak bledow JS (nie dziala/start)', not pg.errs, pg.errs); await ctx.close()
        # recording (state from the service)
        ctx, pg = await deck_page(b, 'start', query=q + 'recording')
        ok = await until(pg, "document.querySelector('#status-slot').dataset.service === 'recording'", 3000); r = await pg.evaluate(SVC_STATE)
        check(f'usluga {ui}: nagrywa', ok and 'Usługa nagrywa' in r['slot'] and r['label'].startswith('Nagrywanie'), r)
        await svc_shot(pg, ui + '-3-nagrywa')
        if ui == 'deck': await deck_fit(pg, 'usluga-nagrywa', problems)
        await ctx.close()
        # a write during recording: waits for the recording to end, then applied
        ctx, pg = await deck_page(b, 'start', query=q + 'waiting')
        ok = await until(pg, "(document.querySelector('.svc-apply') || {}).textContent === 'Zastosuję po zakończeniu nagrania'", 3000)
        await svc_shot(pg, ui + '-4-czeka-na-koniec-nagrania')
        if ui == 'deck': await deck_fit(pg, 'usluga-czeka', problems)
        await pg.wait_for_timeout(1300)
        still = await pg.evaluate("document.querySelector('.svc-apply').dataset.apply")
        await pg.click('#rec-btn')
        done = await until(pg, "(document.querySelector('.svc-apply') || {}).textContent === 'Zmiany zastosowane'", 8000)
        check(f'usluga {ui}: zapis w trakcie nagrania czeka, po nagraniu zastosowano', ok and still == 'waiting' and done, (ok, still, done))
        await svc_shot(pg, ui + '-5-zastosowano'); await ctx.close()
        # a write with an idle service (Settings) -> applied immediately
        ctx, pg = await deck_page(b, 'start', query=q + 'running')
        await pg.evaluate("Bridge.setConfig({ language: 'eo' })")
        a1 = await until(pg, "['waiting', 'applying'].includes((document.querySelector('.svc-apply') || {dataset: {}}).dataset.apply)", 2000)
        a2 = await until(pg, "(document.querySelector('.svc-apply') || {dataset: {}}).dataset.apply === 'applied'", 5000)
        check(f'usluga {ui}: zapis przy bezczynnej usludze -> zastosowano', a1 and a2, (a1, a2)); await ctx.close()
        # without the bridge (app_bridge_dir): Nagrywaj (Record) hidden with an explanation
        ctx, pg = await deck_page(b, 'start', query=q + 'nobridge'); r = await pg.evaluate(SVC_STATE)
        check(f'usluga {ui}: bez mostu Nagrywaj ukryty z wyjasnieniem', r['svc'] == 'running' and not r['rec'] and 'app_bridge_dir' in r['hint'], r)
        await svc_shot(pg, ui + '-6-bez-mostu')
        if ui == 'deck': await deck_fit(pg, 'usluga-bez-mostu', problems)
        await ctx.close()
    check('usluga deck: kazdy stan miesci sie w 1280x800 bez przewijania', not problems, problems)

SHORTCUT_TEXT = "() => document.querySelector('.shortcut-hint').textContent"
# Deck: the service shortcut is not under the recording card (the user's choice, the „diktilo-sciagawka-ux” series) - it is in the cheat sheet, the „Wszedzie” (Everywhere) tab
SCIAG_HOTKEY = """async () => { Sciagawka.close(); Sciagawka.open(); await new Promise((r) => setTimeout(r, 200));
  document.getElementById('sciag-tab-all').click();
  const r = [...document.querySelectorAll('.sciag-r')].find((x) => x.querySelector('.sciag-o').textContent.startsWith('Dyktowanie w innych'));
  const out = r ? r.querySelector('.sciag-k').textContent : null; Sciagawka.close(); return out; }"""
async def shortcut_tests(b):
    """TASK-65.3: shortcut hint from get_config.hotkey_label (the core computes it from the backend), not from the hotkey field."""
    ctx, pg = await deck_page(b, 'start', query='?ui=deck')
    base = await pg.evaluate(SCIAG_HOTKEY)
    await pg.evaluate("Bridge.setConfig({ hotkey: 'F9', hotkey_backend: 'pad' })"); pad = await pg.evaluate(SCIAG_HOTKEY)
    await pg.evaluate("Bridge.getConfig = () => Promise.resolve({ hotkey: '', hotkey_mode: 'push_to_talk', hotkey_backend: 'auto', hotkey_kind: 'none', hotkey_label: 'brak skrótu — ustaw w Ustawieniach' })")
    none = await pg.evaluate(SCIAG_HOTKEY)
    check('skrot deck: bez podpisu pod karta; w sciagawce (Wszedzie) etykieta z rdzenia, przy braku skrotu wiersza nie ma',
          not await pg.evaluate("!!document.querySelector('.start-main .shortcut-hint')") and base == 'Ctrl + Alt + Space' and 'View + Menu na padzie' in pad and 'F9' not in pad and none is None and not pg.errs, (base, pad, none, pg.errs))
    await ctx.close()
    for ui in ['desktop']:
        ctx, pg = await deck_page(b, 'start', query='?ui=' + ui)
        problems = []
        base = await pg.evaluate(SHORTCUT_TEXT)
        check(f'skrot {ui}: auto/evdev/portal -> klawisz z configu', base == 'Skrót: Ctrl + Alt + Space (przytrzymaj i mów)', base)
        # gamepad: label from the core (the mock returns it like get_config), without F9 and without guessing in JS
        await pg.evaluate("Bridge.setConfig({ hotkey: 'F9', hotkey_backend: 'pad' }).then(() => App.show('start', false))"); await pg.wait_for_timeout(300)
        pad = await pg.evaluate(SHORTCUT_TEXT)
        check(f'skrot {ui}: backend pad -> przycisk pada, nie F9', 'View + Menu na padzie' in pad and 'F9' not in pad and pad.startswith('Skrót: ') and pad.endswith('(przytrzymaj i mów)'), pad)
        if ui == 'deck': await deck_fit(pg, 'start-skrot-pad', problems)
        await pg.evaluate("Bridge.setConfig({ hotkey_mode: 'toggle' }).then(() => App.show('start', false))"); await pg.wait_for_timeout(300)
        tg = await pg.evaluate(SHORTCUT_TEXT)
        check(f'skrot {ui}: tryb toggle zmienia dopisek, etykieta ta sama', 'View + Menu na padzie' in tg and tg.endswith('(naciśnij, aby zacząć i zakończyć)'), tg)
        # no shortcut: only the hint from the core
        await pg.evaluate("Bridge.getConfig = () => Promise.resolve({ hotkey: '', hotkey_mode: 'push_to_talk', hotkey_backend: 'auto', hotkey_kind: 'none', hotkey_label: 'brak skrótu — ustaw w Ustawieniach' }); App.show('start', false)"); await pg.wait_for_timeout(300)
        none = await pg.evaluate(SHORTCUT_TEXT)
        check(f'skrot {ui}: brak skrotu -> podpowiedz o Ustawieniach', none == 'brak skrótu — ustaw w Ustawieniach', none)
        if ui == 'deck': await deck_fit(pg, 'start-skrot-brak', problems)
        check(f'skrot {ui}: miesci sie w 1280x800 bez przewijania i bez bledow JS', not problems and not pg.errs, (problems, pg.errs)); await ctx.close()
    # settings accept the pad backend (validation + the choice list)
    ctx, pg = await deck_page(b, 'settings', query='?ui=desktop')
    ok = await pg.evaluate("Bridge.setConfig({ hotkey_backend: 'pad' }).then(r => r)")
    opts = await pg.evaluate("[...document.querySelectorAll('select')].map(s => [...s.options].map(o => o.value)).filter(v => v.includes('evdev'))[0]")
    check('ustawienia: hotkey_backend=pad dozwolony i na liscie', ok.get('ok') is True and opts == ['auto', 'portal', 'evdev', 'pad'], (ok, opts)); await ctx.close()

async def history_refresh_tests(b):
    """TASK-65.2 AC3: a result from the service (the result event) refreshes History and Start without restarting the window."""
    ctx, pg = await deck_page(b, 'history', query='?ui=desktop'); await pg.wait_for_selector('.hrow')
    n0 = await pg.evaluate("Bridge.historyCount('')"); first0 = await pg.evaluate("document.querySelector('.screen.hist')._api.recs[0].id")
    await pg.evaluate("MockBackend.simulate('cycle')")
    ok = await until(pg, "(() => { const r = document.querySelector('.screen.hist')._api.recs[0]; return !!r && r.id !== " + json.dumps(first0) + "; })()", 9000)
    n1 = await pg.evaluate("Bridge.historyCount('')")
    top = await pg.evaluate("document.querySelector('.screen.hist .hrow-text').textContent === document.querySelector('.screen.hist')._api.recs[0].final_text")
    check('historia: nowy wpis z uslugi pojawia sie bez restartu okna', ok and n1 == n0 + 1 and top, (ok, n0, n1, top))
    # the user scrolled the list: we do not yank them from their place
    await pg.evaluate("document.querySelector('.hist-scroll').scrollTop = 600"); await pg.wait_for_timeout(100)
    await pg.evaluate("MockBackend.simulate('cycle')"); await pg.wait_for_timeout(3200)
    st = await pg.evaluate("document.querySelector('.hist-scroll').scrollTop")
    check('historia: przewinieta lista nie jest resetowana przez nowy wpis', st >= 500, st)
    check('historia: brak bledow JS', not pg.errs, pg.errs); await ctx.close()
    # Start: the "Ostatnie transkrypcje" (Recent transcriptions) list and the counter refresh after result
    ctx, pg = await deck_page(b, 'start', query='?ui=desktop')
    c0 = await pg.evaluate("document.querySelectorAll('.start-stats .stat-value')[0].textContent")
    await pg.evaluate("MockBackend.simulate('cycle')")
    ok = await until(pg, "document.querySelectorAll('.start-stats .stat-value')[0].textContent !== " + json.dumps(c0), 9000)
    check('start: licznik wpisow rosnie po wyniku z uslugi', ok, (c0, await pg.evaluate("document.querySelectorAll('.start-stats .stat-value')[0].textContent"))); await ctx.close()

# ---------- Deck mode: gamepad handling (TASK-65.6, js/padnav.js) ----------
# BFS over directional actions (synthetic keydown as from a keyboard): every control of the screen reachable with the arrows from the starting element
PAD_BFS = """async (limit) => {
  const raf = () => new Promise(r => requestAnimationFrame(() => r()));
  const SEL = 'button, a[href], input:not([type=hidden]), select, textarea, [role=option], [role=tab], [tabindex="0"]';
  const live = (el) => !el.disabled && !el.closest('[hidden]') && el.getClientRects().length > 0 && !el.classList.contains('skip-link') && !el.classList.contains('sciag-hint');   // the cheat sheet caption: only ≡/touch
  const sig = (el) => el.tagName + '.' + (el.getAttribute('class') || '').replace(/ ?(pad-editing)/g, '') + '|' + (el.getAttribute('aria-label') || el.textContent || el.getAttribute('placeholder') || '').trim().slice(0, 40);
  // the pager buttons are shared by all pages of a block: the key carries the page number (@pN), and restore() goes to that page
  const pgk = (el) => { const hst = el.closest('.deck-paged'); return hst && el.closest('.deck-pager') ? '@p' + hst.dataset.page : ''; };
  const key = (el) => { if (el.id) return '#' + el.id; const box = el.parentElement.closest('[id], [data-field], li, .mode-card') || document.body;
    const same = [...box.querySelectorAll(SEL)].filter(x => sig(x) === sig(el)); return (box.id ? '#' + box.id : sig(box)) + ' > ' + sig(el) + '#' + same.indexOf(el) + pgk(el); };
  const all = () => [...document.querySelectorAll('#app ' + SEL.split(', ').join(', #app '))].filter(live);
  const find = (k) => all().find(el => key(el) === k) || [...document.querySelectorAll(SEL)].find(el => key(el) === k);
  const tab = () => (document.querySelector('.deck-tab[aria-selected=true]') || {}).id;
  const T = new Map(), R = new Set(), Q = [];
  const note = () => all().forEach(el => { const k = key(el); if (!T.has(k)) T.set(k, (el.textContent || el.getAttribute('aria-label') || '').trim().slice(0, 30)); });
  const toPage = async (k) => { const m = k.match(/^#([^ ]+) > .*@p(\\d+)$/); if (!m) return; const box = document.getElementById(m[1]), hst = box && box.querySelector('.deck-paged'); if (!hst) return;
    const panel = box.closest('.deck-tabpanel') || (box.classList.contains('deck-tabpanel') ? box : null);
    if (panel && panel.hidden) { document.getElementById(panel.getAttribute('aria-labelledby')).click(); await raf(); await raf(); }
    for (let g = 0; g < 12 && +hst.dataset.page !== +m[2]; g++) { const b = hst.querySelector(':scope > .deck-pager .' + (+hst.dataset.page < +m[2] ? 'deck-next' : 'deck-prev')); if (!b || b.disabled) break; b.click(); await raf(); await raf(); } };
  const restore = async (k) => { await toPage(k); let el = find(k); if (!el) return null;
    const panel = el.closest('.deck-tabpanel'); if (panel && panel.hidden) { document.getElementById(panel.getAttribute('aria-labelledby')).click(); await raf(); await raf(); el = find(k); if (!el) return null; }
    el.focus(); if (document.activeElement !== el) return null; return el; };
  // the History list is paginated (thousands of rows on consecutive pages): the BFS covers the rows of the 1st page, the further pages are guarded by a separate test (ArrowDown across the page boundary)
  const P1 = new Set([...document.querySelectorAll('.hrow')].map(x => '#' + x.id));
  const a0 = document.activeElement; if (!a0 || a0 === document.body) return { error: 'brak fokusu startowego' };
  const start = key(a0); R.add(start); Q.push(start); note(); let steps = 0;
  while (Q.length && steps < limit) {
    const k = Q.shift();
    for (const dir of ['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight']) {
      const el = await restore(k); if (!el) break; const t0 = tab(); steps++;
      el.dispatchEvent(new KeyboardEvent('keydown', { key: dir, bubbles: true, cancelable: true }));
      if (tab() !== t0) { await raf(); await raf(); }
      const a = document.activeElement; note();
      if (a && a !== document.body && a.id !== 'main') { const ka = key(a); if (!R.has(ka)) { R.add(ka); Q.push(ka); } }
    }
  }
  return { start: start, steps: steps, targets: T.size, reached: R.size, missing: [...T.keys()].filter(k => !R.has(k) && !(k.startsWith('#hr-') && !P1.has(k))).map(k => k + ' (' + T.get(k) + ')') };
}"""
FOCUS_STYLE = """() => { const el = document.activeElement, cs = getComputedStyle(el);
  return { tag: el.tagName, cls: el.className, outline: cs.outlineStyle !== 'none' && parseFloat(cs.outlineWidth) >= 4, color: cs.outlineColor, shadow: cs.boxShadow !== 'none' }; }"""
FAKE_PAD = """(() => { const b = () => ({ pressed: false, touched: false, value: 0 });
  window.__pad = { id: 'Steam Virtual Gamepad (test)', index: 0, connected: true, mapping: 'standard', timestamp: 0, axes: [0, 0, 0, 0], buttons: Array.from({ length: 17 }, b) };
  window.__padCalls = 0; navigator.getGamepads = () => { window.__padCalls++; return [window.__pad, null, null, null]; };
  Document.prototype.hasFocus = () => true; })();"""

async def pad_press(pg, btn, ms=70):
    await pg.evaluate(f"window.__pad.buttons[{btn}] = {{ pressed: true, touched: true, value: 1 }}"); await pg.wait_for_timeout(ms)
    await pg.evaluate(f"window.__pad.buttons[{btn}] = {{ pressed: false, touched: false, value: 0 }}"); await pg.wait_for_timeout(60)

async def act(pg):
    return await pg.evaluate("(() => { const a = document.activeElement; return a ? (a.id || a.className || a.tagName) + '|' + (a.textContent || a.getAttribute('aria-label') || '').trim().slice(0, 24) : null; })()")

async def pad_tests(b):
    shots = os.environ.get('DIKTILO_PAD_SHOTS')
    if shots: os.makedirs(shots, exist_ok=True)
    async def shot(pg, name):
        if shots: await pg.screenshot(path=os.path.join(shots, name + '.png'))
    problems = []
    # (a) reachability with arrows: every screen (+ the mode editor), Settings through all tabs
    for hash_, wait, label in [('start', '#rec-btn', 'Start'), ('history', '.hrow', 'Historia'), ('modes', '.mode-card', 'Tryby'), ('settings', '.deck-tab', 'Ustawienia')]:
        ctx, pg = await deck_page(b, hash_); await pg.wait_for_selector(wait); await pg.wait_for_timeout(300)
        first = await act(pg)
        r = await pg.evaluate(PAD_BFS, 4000)
        check(f'pad: {label} - kazda kontrolka osiagalna strzalkami (start: {first})', 'error' not in r and not r['missing'] and r['targets'] >= 5, r)
        if hash_ == 'modes':
            await pg.evaluate("document.querySelector('.mode-card[id^=edit-]').focus()"); await pg.keyboard.press('Enter')
            await pg.wait_for_selector('.deck-paged .setting-row'); await pg.wait_for_timeout(250)
            r = await pg.evaluate(PAD_BFS, 4000)
            check('pad: edytor trybu - kazde pole osiagalne strzalkami', 'error' not in r and not r['missing'] and r['targets'] >= 8, r)
        check(f'pad: brak bledow JS ({label})', not pg.errs, pg.errs); await ctx.close()

    # (b) Enter activates, Esc goes back; (f) visible focus on every element type
    ctx, pg = await deck_page(b, 'start'); await pg.wait_for_selector('#rec-btn'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("[document.activeElement.id, !!document.querySelector('.pad-legend'), (document.querySelector('.sciag-hint') || {}).textContent]")
    check('pad: Start - fokus startowy na Nagrywaj, bez legendy, w rogu tylko wejscie do sciagawki', r[0] == 'rec-btn' and not r[1] and r[2] == '≡ przytrzymane: skróty', r)
    styles = {}
    styles['przycisk glowny'] = await pg.evaluate(FOCUS_STYLE); await shot(pg, 'start-nagrywaj')
    await pg.keyboard.press('ArrowLeft'); styles['pozycja paska bocznego'] = await pg.evaluate(FOCUS_STYLE)
    r = await act(pg); check('pad: w lewo z tresci = pasek boczny (pozycja na tej wysokosci)', r.startswith('tab-'), r)
    await shot(pg, 'start-sidebar')
    for _ in range(4):
        if await pg.evaluate("document.activeElement.dataset.view") == 'history': break
        await pg.keyboard.press('ArrowDown')   # History is below Start; the vertical sidebar does not go out into the content
    await pg.keyboard.press('Enter'); await pg.wait_for_selector('.hrow'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("[location.hash, document.activeElement.classList.contains('hrow'), document.activeElement.closest('#main') !== null]")
    check('pad: A na pozycji paska = ekran + fokus w tresci (Historia: wiersz)', r == ['#history', True, True], r)
    styles['wiersz listy'] = await pg.evaluate(FOCUS_STYLE); await shot(pg, 'historia-wiersz')
    await pg.keyboard.press('Enter'); r = await pg.evaluate("[!!document.activeElement.closest('.hist-detail'), document.activeElement.tagName]")
    check('pad: Enter na wierszu = podglad (fokus w podgladzie)', r[0], r)
    await pg.keyboard.press('Escape'); r = await pg.evaluate("[document.activeElement.classList.contains('hrow'), document.activeElement.getAttribute('aria-selected')]")
    check('pad: Esc z podgladu Historii wraca na wiersz listy', r == [True, 'true'], r)
    await pg.keyboard.press('ArrowUp'); r = await act(pg); check('pad: z pierwszego wiersza w gore = wyszukiwarka', r.startswith('hist-search'), r)
    styles['pole tekstowe'] = await pg.evaluate(FOCUS_STYLE)
    await pg.keyboard.press('Enter'); await pg.keyboard.type('xyz')
    r = await pg.evaluate("[document.activeElement.classList.contains('pad-editing')]")
    check('pad: pisanie ze zwyklej klawiatury = edycja w polu', r[0], r)
    styles['pole w edycji'] = await pg.evaluate(FOCUS_STYLE); await shot(pg, 'historia-edycja-pola')
    await pg.keyboard.press('Escape')
    r = await pg.evaluate("[document.activeElement.id, document.activeElement.value, document.activeElement.classList.contains('pad-editing')]")
    check('pad: Esc konczy edycje bez utraty wartosci (fokus zostaje w polu)', r == ['hist-search', 'xyz', False], r)
    await pg.keyboard.press('Escape'); r = await act(pg)
    check('pad: Esc na ekranie = fokus do paska bocznego; drugi Esc nic', r.startswith('tab-history'), r)
    await pg.keyboard.press('Escape'); r2 = await act(pg); check('pad: Esc w pasku bocznym nic nie robi', r2 == r and await pg.evaluate("location.hash") == '#history', r2)
    # (c) L1/R1 = ] / [ and E / Q
    seq = []
    for k in [']', ']', 'e', 'E', '[', 'q']:
        await pg.keyboard.press(k); await pg.wait_for_timeout(200); seq.append(await pg.evaluate("location.hash"))
    check('pad: L1/R1 ([ ] i Q/E) przelaczaja ekrany w kolejnosci paska (z zawijaniem)', seq == ['#modes', '#settings', '#start', '#history', '#start', '#settings'], seq)
    r = await pg.evaluate("[!!document.activeElement.closest('#main'), document.activeElement.className]")
    check('pad: po zmianie ekranu fokus na pierwszym elemencie tresci', r[0], r)
    check('pad: brak bledow JS (nawigacja)', not pg.errs, pg.errs); await ctx.close()

    # Modes: Enter turns the switch on once, editor: Enter opens, Esc goes back; (d) PageDown/PageUp
    ctx, pg = await deck_page(b, 'modes'); await pg.wait_for_selector('.mode-card'); await pg.wait_for_timeout(300)
    await pg.evaluate("document.getElementById('gate-modes').focus()")
    c0 = await pg.evaluate("document.activeElement.getAttribute('aria-checked')"); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(150)
    c1 = await pg.evaluate("document.activeElement.getAttribute('aria-checked')"); await pg.keyboard.press('Space'); await pg.wait_for_timeout(150)
    c2 = await pg.evaluate("document.activeElement.getAttribute('aria-checked')")
    check('pad: Enter/Spacja przelaczaja przelacznik dokladnie raz', c0 != c1 and c2 == c0, (c0, c1, c2))
    styles['przelacznik'] = await pg.evaluate(FOCUS_STYLE); await shot(pg, 'tryby-przelacznik')
    await pg.evaluate("(async () => { for (let i = 0; i < 10; i++) await Bridge.addMode({ id: 'p' + i, name: 'Tryb ' + i, icon: '📋', output: 'paste', enhance: true }); App.show('modes', false); })()")
    await pg.wait_for_selector('#edit-p9'); await pg.wait_for_timeout(400)
    p0 = await pg.evaluate("document.querySelector('.deck-paged').dataset.page"); await pg.keyboard.press('PageDown'); await pg.wait_for_timeout(200)
    p1 = await pg.evaluate("[document.querySelector('.deck-paged').dataset.page, !!document.activeElement.closest('.deck-view')]")
    await pg.keyboard.press('PageUp'); await pg.wait_for_timeout(200); p2 = await pg.evaluate("document.querySelector('.deck-paged').dataset.page")
    check('pad: PageDown/PageUp zmieniaja strone i fokus na niej', p0 == '1' and p1 == ['2', True] and p2 == '1', (p0, p1, p2))
    await pg.evaluate("document.querySelector('.nav-item[aria-selected=true]').focus()"); await pg.keyboard.press('PageDown'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("document.querySelector('.deck-paged').dataset.page")
    check('pad: PageDown z paska bocznego zmienia strone ekranu', r == '2', r); await pg.keyboard.press('PageUp'); await pg.wait_for_timeout(200)
    await pg.evaluate("document.querySelector('.mode-card[id^=edit-]').focus()"); styles['przycisk'] = await pg.evaluate(FOCUS_STYLE)
    await pg.keyboard.press('Enter'); await pg.wait_for_selector('.deck-paged .setting-row'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("[document.activeElement.tagName, !!document.querySelector('.header-left')]")
    check('pad: Enter na Edytuj otwiera edytor trybu (fokus na nazwie)', r == ['INPUT', True], r)
    await pg.keyboard.press('Enter'); await pg.keyboard.type('Q'); await pg.keyboard.press('Escape')
    r = await pg.evaluate("[!!document.querySelector('.header-left'), document.activeElement.value]")
    check('pad: Esc w edytowanym polu edytora konczy edycje, edytor zostaje', r[0] and r[1].endswith('Q'), r)
    # a choice list instead of the native select
    await pg.evaluate("[...document.querySelectorAll('.deck-paged select')][0].focus()"); styles['lista wyboru'] = await pg.evaluate(FOCUS_STYLE)
    v0 = await pg.evaluate("document.activeElement.value"); await pg.keyboard.press('ArrowDown')
    r = await pg.evaluate("[document.querySelector('select').value, document.activeElement.tagName]")
    await pg.evaluate("[...document.querySelectorAll('.deck-paged select')][0].focus()"); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(100)
    r2 = await pg.evaluate("[!!document.querySelector('.pad-picker'), document.activeElement.getAttribute('aria-selected'), document.querySelectorAll('.pad-option').length]")
    styles['opcja listy'] = await pg.evaluate(FOCUS_STYLE); await shot(pg, 'tryby-lista-wyboru')
    await pg.keyboard.press('ArrowDown'); await pg.keyboard.press('Enter'); await pg.wait_for_timeout(100)
    r3 = await pg.evaluate("[!!document.querySelector('.pad-picker'), document.activeElement.tagName, document.activeElement.value]")
    await pg.keyboard.press('Enter'); await pg.keyboard.press('Escape'); await pg.wait_for_timeout(100)
    r4 = await pg.evaluate("[!!document.querySelector('.pad-picker'), document.activeElement.tagName, document.activeElement.value]")
    check('pad: lista wyboru: strzalka nie zmienia selecta, A otwiera, A wybiera (change), B zamyka bez zmiany',
          r[0] == v0 and r2[0] and r2[1] == 'true' and r2[2] >= 2 and r3[0] is False and r3[1] == 'SELECT' and r3[2] != v0 and r4 == [False, 'SELECT', r3[2]], (v0, r, r2, r3, r4))
    await pg.evaluate("document.querySelector('.header-left .btn').focus()"); await pg.keyboard.press('Escape'); await pg.wait_for_timeout(250)
    r = await pg.evaluate("[!!document.querySelector('.header-left'), !!document.querySelector('.mode-card')]")
    check('pad: Esc w edytorze trybu (na przycisku Wstecz) wraca do listy', r == [False, True], r)
    check('pad: brak bledow JS (Tryby)', not pg.errs, pg.errs); await ctx.close()

    # Settings: tabs (selection follows focus), focus visible on a tab, a segment, a pager button
    ctx, pg = await deck_page(b, 'settings'); await pg.wait_for_selector('.deck-tab'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("[document.activeElement.classList.contains('deck-tab'), document.activeElement.getAttribute('aria-selected')]")
    check('pad: Ustawienia - fokus startowy na wybranej zakladce', r == [True, 'true'], r)
    styles['zakladka'] = await pg.evaluate(FOCUS_STYLE)
    await pg.keyboard.press('ArrowDown'); await pg.wait_for_timeout(100)
    r = await pg.evaluate("[document.activeElement.getAttribute('aria-selected'), document.querySelector('.deck-tabs').dataset.tab]")
    check('pad: w dol po zakladkach od razu pokazuje sekcje', r == ['true', '1'], r)
    await pg.keyboard.press('ArrowRight'); r = await pg.evaluate("!!document.activeElement.closest('.deck-tabpanel')"); check('pad: w prawo z zakladki = pola sekcji', r, r)
    await shot(pg, 'ustawienia-pole')
    FIND_IN_TABS = """async (sel) => { const raf = () => new Promise(r => requestAnimationFrame(() => r()));
      for (const t of document.querySelectorAll('.deck-tab')) { t.click(); await raf(); await raf();
        const s = [...document.querySelectorAll('.deck-tabpanel:not([hidden]) ' + sel)].find(x => x.offsetParent); if (s) { t.focus(); await raf(); s.focus(); await raf(); return document.activeElement === s; } } return false; }"""
    seg = await pg.evaluate(FIND_IN_TABS, '.segmented button')
    if seg: styles['segment'] = await pg.evaluate(FOCUS_STYLE)
    pag = await pg.evaluate(FIND_IN_TABS, '.deck-pager:not([hidden]) .deck-next:not([disabled])')
    if pag: styles['przycisk pagera'] = await pg.evaluate(FOCUS_STYLE); await shot(pg, 'ustawienia-pager')
    ta = await pg.evaluate(FIND_IN_TABS, 'textarea')
    if ta: styles['pole wielowierszowe'] = await pg.evaluate(FOCUS_STYLE)
    check('pad: Ustawienia maja segment, pager i pole wielowierszowe do sprawdzenia', seg and pag and ta, (seg, pag, ta))
    check('pad: brak bledow JS (Ustawienia)', not pg.errs, pg.errs); await ctx.close()
    bad = {k: v for k, v in styles.items() if not v['outline']}
    check('pad: widoczny fokus (obrys >= 4 px) na kazdym typie elementu (%d typow)' % len(styles), not bad and len(styles) >= 12, bad or list(styles))

    # (e) Gamepad API: d-pad/stick/A/B/L1/R1/L2/R2 = the same effects; View/Menu/Steam/L3/R3 nothing
    ctx, pg = await deck_page(b, 'start', init=FAKE_PAD); await pg.wait_for_selector('#rec-btn'); await pg.wait_for_timeout(300)
    await pg.evaluate("window.dispatchEvent(new Event('gamepadconnected'))"); await pg.wait_for_timeout(150)
    r = await pg.evaluate("[PadNav.state.looping, PadNav.state.polls > 0, document.documentElement.dataset.pad]")
    check('pad API: petla dziala po gamepadconnected, pad rozpoznany (data-pad)', r[0] and r[1] and r[2] == 'standard', r)
    a0 = await act(pg)
    for btn in [8, 9, 16, 10, 11, 2, 3]: await pad_press(pg, btn)
    r = await pg.evaluate("[location.hash, document.querySelector('.recorder').dataset.state]")
    check('pad API: View/Menu/Steam/L3/R3/X/Y nie ruszaja fokusu ani nagrania', await act(pg) == a0 and r == ['#start', 'idle'], (a0, r))
    await pad_press(pg, 14); a1 = await act(pg)
    await pg.evaluate("document.getElementById('rec-btn').focus()"); await pg.keyboard.press('ArrowLeft'); k1 = await act(pg)
    check('pad API: d-pad w lewo = strzalka w lewo', a1 == k1 and a1.startswith('tab-'), (a1, k1))
    await pad_press(pg, 15); r = await pg.evaluate("!!document.activeElement.closest('#main')"); check('pad API: d-pad w prawo wraca do tresci', r, await act(pg))
    await pg.evaluate("document.getElementById('rec-btn').focus()")
    await pg.evaluate("window.__pad.axes[0] = -0.9"); await pg.wait_for_timeout(80); await pg.evaluate("window.__pad.axes[0] = 0"); await pg.wait_for_timeout(60)
    r = await act(pg); check('pad API: drazek w lewo (martwa strefa 0,5) = w lewo', r == a1, (r, a1))
    await pg.evaluate("window.__pad.axes[0] = 0.3"); await pg.wait_for_timeout(120); await pg.evaluate("window.__pad.axes[0] = 0")
    r2 = await act(pg); check('pad API: drazek w martwej strefie nic', r2 == r, r2)
    await pad_press(pg, 13, 900); r = await pg.evaluate("document.activeElement.getAttribute('data-view')")
    check('pad API: przytrzymanie d-pad w dol powtarza ruch (400/120 ms)', r == 'settings', r)
    await pad_press(pg, 12); await pad_press(pg, 12)
    await pad_press(pg, 0); await pg.wait_for_selector('.hrow'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("[location.hash, document.activeElement.classList.contains('hrow')]")
    check('pad API: A na pozycji paska = ekran Historia', r == ['#history', True], r)
    await pad_press(pg, 0); r1 = await pg.evaluate("!!document.activeElement.closest('.hist-detail')")
    await pad_press(pg, 1); r2 = await pg.evaluate("document.activeElement.classList.contains('hrow')")
    check('pad API: A = podglad, B = powrot do listy', r1 and r2, (r1, r2))
    h0 = await pg.evaluate("document.querySelector('.hist-pane .deck-page-label').textContent"); await pad_press(pg, 7)
    h1 = await pg.evaluate("document.querySelector('.hist-pane .deck-page-label').textContent"); await pad_press(pg, 6)
    h2 = await pg.evaluate("document.querySelector('.hist-pane .deck-page-label').textContent")
    check('pad API: R2/L2 = nastepna/poprzednia strona', h1 != h0 and h2 == h0, (h0, h1, h2))
    await pad_press(pg, 5); await pg.wait_for_timeout(200); s1 = await pg.evaluate("location.hash"); await pad_press(pg, 4); await pg.wait_for_timeout(200)
    s2 = await pg.evaluate("location.hash"); check('pad API: R1/L1 = nastepny/poprzedni ekran', (s1, s2) == ('#modes', '#history'), (s1, s2))
    # on-screen keyboard (TASK-66, shared overlay): A on a field opens, A types, X deletes, Y space, L1 Shift, R1 digits, B closes
    await pg.evaluate("(() => { const e = document.getElementById('hist-search'); e.value = ''; e.focus(); window.__chg = 0; window.__inp = 0; e.addEventListener('change', () => window.__chg++); e.addEventListener('input', () => window.__inp++); })()")
    await pad_press(pg, 0)
    r = await pg.evaluate("[Keyboard.isOpen(), document.activeElement.classList.contains('kbd-key'), !!document.activeElement.closest('.kbd-dock'), document.getElementById('hist-search').classList.contains('pad-editing'), !!document.querySelector('.kbd-hints')]")
    check('pad API: A na polu = klawiatura ekranowa (fokus na klawiszu, pole oznaczone, bez rzedu podpowiedzi)', r == [True, True, True, True, False], r)
    d = await pg.evaluate("(() => { const r = document.querySelector('.kbd-dock').getBoundingClientRect(); return [r.top, r.bottom, r.left, r.right, innerWidth, innerHeight]; })()")
    check('klawiatura: nakladka w oknie 1280x800 (nizej niz 300 px od gory, do dolu ekranu)', d[0] >= 300 and abs(d[1] - d[5]) <= 1 and d[2] == 0 and d[3] == d[4], d)
    k0 = await pg.evaluate("document.activeElement.getAttribute('aria-label')")
    await pad_press(pg, 0); v1 = await pg.evaluate("document.getElementById('hist-search').value")
    check('klawiatura: A wpisuje klawisz z fokusem', v1 == k0, (k0, v1))
    await pad_press(pg, 3); v2 = await pg.evaluate("document.getElementById('hist-search').value")
    check('klawiatura: Y = spacja', v2 == k0 + ' ', v2)
    await pad_press(pg, 2); await pad_press(pg, 2); v3 = await pg.evaluate("document.getElementById('hist-search').value")
    check('klawiatura: X = usun znak', v3 == '', v3)
    await pad_press(pg, 4); sh = await pg.evaluate("[document.querySelector('.kbd-key[aria-pressed]').getAttribute('aria-pressed'), document.querySelector('.kbd-row:nth-child(2) .kbd-key').textContent]")
    check('klawiatura: L1 = wielkie litery na jedna litere', sh == ['true', 'Q'], sh)
    await pad_press(pg, 0); v4 = await pg.evaluate("[document.getElementById('hist-search').value, document.querySelector('.kbd-row:nth-child(2) .kbd-key').textContent]")
    check('klawiatura: po wielkiej literze Shift sam sie wylacza', v4[0] == k0.upper() and v4[1] == 'q', v4)
    await pad_press(pg, 12); await pad_press(pg, 12); await pad_press(pg, 0); v5 = await pg.evaluate("document.getElementById('hist-search').value")
    check('klawiatura: rzad polskich liter (ą ć ę ł ń ó ś ź ż), d-pad w gore', v5[-1] in 'ąćęłńóśźż' and len(v5) == 2, v5)
    await shot(pg, 'klawiatura-litery')
    await pad_press(pg, 5); rr = await pg.evaluate("[...document.querySelectorAll('.kbd-row')[0].querySelectorAll('.kbd-key')].map(b => b.textContent).join('')")
    check('klawiatura: R1 = cyfry i znaki', rr == '1234567890', rr)
    await shot(pg, 'klawiatura-znaki')
    await pad_press(pg, 6); await pad_press(pg, 6); await pad_press(pg, 0)
    v6 = await pg.evaluate("document.getElementById('hist-search').value")
    check('klawiatura: L2 przesuwa kursor w lewo (wstawienie przed ostatnimi znakami)', len(v6) == 3 and v6[-1] == v5[-1], v6)
    await pad_press(pg, 1)
    r = await pg.evaluate("[Keyboard.isOpen(), document.activeElement.id, document.getElementById('hist-search').classList.contains('pad-editing'), window.__chg, window.__inp > 0]")
    check('klawiatura: B zamyka, fokus wraca na pole, pole dostaje jedno zdarzenie change', r == [False, 'hist-search', False, 1, True], r)
    await pad_press(pg, 0); await pad_press(pg, 3); await pg.keyboard.press('Escape')
    r = await pg.evaluate("[Keyboard.isOpen(), document.activeElement.id]")
    check('klawiatura: Esc ze zwyklej klawiatury tez zamyka', r == [False, 'hist-search'], r)
    await pad_press(pg, 0); await pg.click('.kbd-key[aria-label="m"]')
    r = await pg.evaluate("[Keyboard.isOpen(), document.getElementById('hist-search').value.includes('m')]")
    check('klawiatura: dotyk/mysz na klawiszu wpisuje znak', r == [True, True], r)
    await pg.mouse.click(300, 60); await pg.wait_for_timeout(100)
    check('klawiatura: dotkniecie poza nakladka zamyka ja', not await pg.evaluate("Keyboard.isOpen()"))
    await pg.evaluate("document.getElementById('hist-search').focus()"); await pad_press(pg, 0); await pad_press(pg, 15); await pad_press(pg, 4)
    await pg.evaluate("document.getElementById('tab-modes').click()"); await pg.wait_for_timeout(300)
    check('klawiatura: zmiana ekranu zamyka nakladke (pole znika z DOM)', not await pg.evaluate("Keyboard.isOpen()"))
    await pg.evaluate("Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true }); document.dispatchEvent(new Event('visibilitychange'))")
    await pg.wait_for_timeout(120); n0 = await pg.evaluate("PadNav.state.polls"); await pg.wait_for_timeout(200); n1 = await pg.evaluate("[PadNav.state.polls, PadNav.state.looping]")
    check('pad API: okno ukryte = petla stoi', n1[0] == n0 and n1[1] is False, (n0, n1))
    check('pad API: brak bledow JS', not pg.errs, pg.errs); await ctx.close()

    # (g) desktop without the flag: no legend, no gamepad loop, arrows as before (app.js)
    ctx, pg = await deck_page(b, 'start', query='', init=FAKE_PAD); await pg.wait_for_selector('#rec-btn')
    await pg.evaluate("window.dispatchEvent(new Event('gamepadconnected'))"); await pg.wait_for_timeout(200)
    await pg.evaluate("document.getElementById('rec-btn').focus()"); await pg.keyboard.press('ArrowLeft')
    r = await pg.evaluate("[PadNav.on, !!document.querySelector('.pad-legend'), window.__padCalls, PadNav.state.polls, document.activeElement.classList.contains('nav-item'), document.documentElement.classList.contains('padnav')]")
    check('pad: desktop bez zmian (brak legendy i petli pada, strzalki z app.js)', r == [False, False, 0, 0, True, False], r)
    await ctx.close()

# ---------- Feedback with a window (TASK-66.6; popup TASK-90): a separate page fidbek.html, its own gamepad loop, shared on-screen keyboard ----------
FB_SHOTS = os.environ.get('DIKTILO_FB_SHOTS')
FB_TRACK = """(() => { window.__closed = 0; window.__sent = [];
  const c = Bridge.fidbekClose; Bridge.fidbekClose = () => { window.__closed++; return c(); };
  const s = Bridge.fidbekSend; Bridge.fidbekSend = (t, w, se) => { window.__sent.push([t, w, !!se]); return s(t, w, se); }; })()"""
FB_STATE = """() => { const q = (s) => document.querySelector(s), vis = (el) => !!el && el.getClientRects().length > 0, a = document.activeElement;
  return { state: q('#fb').dataset.state, live: q('#fb').dataset.live || '', focus: a.id || a.className || a.tagName, shot: q('#fb').dataset.shot,
    btns: [...document.querySelectorAll('#fb-actions .fb-btn')].filter(vis).map(b => b.querySelector('kbd').textContent + ' ' + b.querySelector('span').textContent),
    text: q('#fb-text').value, msg: q('#fb-msg').textContent, msgKind: q('#fb').dataset.msg || '', title: q('#fb-result-title').textContent,
    ticket: vis(q('#fb-ticket')) ? q('#fb-ticket').textContent : null, detail: q('#fb-result-detail').textContent, cancel: q('#fb-cancel-label').textContent,
    kb: !!(window.Keyboard && Keyboard.isOpen()), closed: window.__closed, sent: window.__sent, ctx: vis(q('#fb-ctx')) ? q('#fb-ctx').textContent : null,
    session: q('#fb-session').getAttribute('aria-checked') }; }"""
FB_FOCUS = "() => { const cs = getComputedStyle(document.activeElement); return { id: document.activeElement.id, w: cs.outlineWidth, off: cs.outlineOffset, style: cs.outlineStyle }; }"

async def fb_page(b, query='?ui=deck', init=None, ready='form'):
    ctx = await b.new_context(viewport={'width': 1280, 'height': 800})
    await ctx.add_init_script(FAKE_PAD)
    if init: await ctx.add_init_script(init)
    pg = await ctx.new_page(); pg.errs = []
    pg.on('pageerror', lambda e: pg.errs.append('PAGEERR ' + str(e)))
    await pg.goto(U + 'fidbek.html' + query)
    await pg.wait_for_selector(f'#fb[data-state="{ready}"]'); await pg.wait_for_timeout(350)
    await pg.evaluate(FB_TRACK)
    return ctx, pg

async def fb_shot(pg, name):
    if FB_SHOTS:
        os.makedirs(FB_SHOTS, exist_ok=True); await pg.screenshot(path=os.path.join(FB_SHOTS, name + '.png'))

async def fb_hold(pg, btn, ms):
    await pg.evaluate(f"window.__pad.buttons[{btn}] = {{ pressed: true, touched: true, value: 1 }}"); await pg.wait_for_timeout(ms)
    await pg.evaluate(f"window.__pad.buttons[{btn}] = {{ pressed: false, touched: false, value: 0 }}"); await pg.wait_for_timeout(60)

# gamepad buttons; in Deck mode WebKitGTK reports X and Y swapped relative to the standard (TASK-72): X = index 3, Y = index 2; View = 8, Menu = 9
PB_A, PB_B, PB_X, PB_Y, PB_L1, PB_R1, PB_UP, PB_DOWN, PB_LEFT, PB_RIGHT = 0, 1, 3, 2, 4, 5, 12, 13, 14, 15
PB_VIEW, PB_MENU = 8, 9

async def pad_chord(pg, btns, ms=120):
    await pg.evaluate("(bs) => bs.forEach(b => window.__pad.buttons[b] = { pressed: true, touched: true, value: 1 })", btns); await pg.wait_for_timeout(ms)
    await pg.evaluate("(bs) => bs.forEach(b => window.__pad.buttons[b] = { pressed: false, touched: false, value: 0 })", btns); await pg.wait_for_timeout(80)

async def fb_shot_off(pg):   # screenshot "nie" (no): Y opens the preview, A toggles, B closes
    await pad_press(pg, PB_Y); await pad_press(pg, PB_A); await pad_press(pg, PB_B)

async def fidbek_tests(b):
    problems = []
    st = lambda pg: pg.evaluate(FB_STATE)

    # ---- popup (Deck, TASK-90): a 920 px card in the center, over a dimmed screenshot of the app; four buttons, the screenshot and session as toggles ----
    ctx, pg = await fb_page(b)
    s = await st(pg)
    g = await pg.evaluate("""() => { const q = (s) => document.querySelector(s), r = (s) => q(s).getBoundingClientRect(), card = r('#fb'), shot = r('#fb-shot'), bar = r('#fb-bar'), act = r('#fb-actions'), tx = r('#fb-text'), se = r('#fb-session'), hint = q('#fb-hint');
      const bg = q('#fb-bg'), zoomKbd = q('#fb-shot-zoom kbd'), hcs = getComputedStyle(hint);
      return { cx: Math.round(card.left + card.width / 2), cy: Math.round(card.top + card.height / 2), cardW: Math.round(card.width), cardH: Math.round(card.height), cardTop: card.top, cardBottom: card.bottom,
        bg: !!bg.getAttribute('src') && bg.getClientRects().length > 0 && getComputedStyle(bg).opacity < 0.6, bgCover: Math.round(bg.getBoundingClientRect().width),
        shotW: Math.round(shot.width), textL: Math.round(tx.left - card.left), textR: Math.round(card.right - tx.right), textAbove: tx.bottom <= bar.top, barAboveSession: bar.bottom <= se.top, sessionAboveActions: se.bottom <= act.top,
        zoomKbd: zoomKbd && zoomKbd.textContent, hint: hint.textContent, hintPx: hcs.fontSize, ctxPx: getComputedStyle(q('#fb-ctx')).fontSize,
        session: q('#fb-session').getAttribute('aria-checked'), sessionLabel: q('#fb-session-label').textContent, title: q('#fb-title').textContent, placeholder: q('#fb-text').placeholder }; }""")
    check('fidbek popup: karta wysrodkowana (920 px), nie zaslania calego ekranu', abs(g['cx'] - 640) <= 1 and abs(g['cy'] - 400) <= 1 and g['cardW'] == 920 and g['cardH'] < 700 and g['cardTop'] > 40 and g['cardBottom'] < 760, g)
    check('fidbek popup: tlo = przyciemniony zrzut aplikacji na calym ekranie', g['bg'] and g['bgCover'] == 1280, g)
    check('fidbek popup: tytul "Uwaga do tiketu", odznaka "<widok> · <aplikacja>" 18 px', g['title'] == 'Uwaga do tiketu' and s['ctx'] == 'Konsole · steamdeck' and g['ctxPx'] == '18px', (g['title'], s['ctx']))
    check('fidbek popup: pole tekstu na cala szerokosc karty (margines 28 px + ramka), pod nim zrzut, sesja, przyciski', 28 <= g['textL'] <= 30 and g['textL'] == g['textR'] and g['textAbove'] and g['barAboveSession'] and g['sessionAboveActions'], g)
    check('fidbek popup: cztery przyciski X Pisz, View+≡ Dyktuj, ≡ Wyslij, B Anuluj', s['btns'] == ['X Pisz', 'View+≡ Dyktuj', '≡ Wyślij', 'B Anuluj'], s['btns'])
    check('fidbek popup: pole "Od razu uruchom sesje w projekcie <aplikacja>" domyslnie wylaczone', g['session'] == 'false' and g['sessionLabel'] == 'Od razu uruchom sesję w projekcie steamdeck', g)
    check('fidbek popup: Y = odznaka "Podglad" na miniaturze 128 px, przelacznik zrzutu na "tak"', g['zoomKbd'] == 'Y' and g['shotW'] == 128 and s['shot'] == 'on', g)
    check('fidbek popup: dolna linia 18 px mowi, ze wysylka idzie w tle', 'w tle' in g['hint'] and 'powiadomieniu' in g['hint'] and g['hintPx'] == '18px', g['hint'])
    check('fidbek: fokus startowy w polu tekstowym', s['focus'] == 'fb-text', s['focus'])
    f = await pg.evaluate(FB_FOCUS)
    check('fidbek: widoczny fokus 4 px solid, offset 2 px (jak deck.css)', f['w'] == '4px' and f['off'] == '2px' and f['style'] == 'solid', f)
    kb = await pg.evaluate("[...document.querySelectorAll('#fb-actions .fb-btn kbd')].filter(k => k.getClientRects().length).map(k => k.getBoundingClientRect().width)")
    check('fidbek: odznaka View+≡ szersza od okraglych odznak pojedynczych przyciskow', kb[1] > 50 and kb[0] == 34 and kb[2] == 34, kb)
    await deck_fit(pg, 'fidbek-formularz', problems); await fb_shot(pg, '1-formularz')

    # D-pad: rows text field → screenshot (thumbnail + toggle) → session → buttons; sideways within a row
    await pad_press(pg, PB_DOWN); s = await st(pg)
    check('fidbek pad: D-pad w dol z pola schodzi na miniature zrzutu', s['focus'] == 'fb-shot', s['focus'])
    await pad_press(pg, PB_RIGHT); s = await st(pg)
    check('fidbek pad: w prawo z miniatury na przelacznik "Zalacz zrzut ekranu"', s['focus'] == 'fb-shot-toggle', s['focus'])
    await pad_press(pg, PB_A); s1 = await st(pg); await pad_press(pg, PB_A); s2 = await st(pg)
    check('fidbek pad: A na przelaczniku zalacza/odlacza zrzut', s1['shot'] == 'off' and s2['shot'] == 'on', (s1['shot'], s2['shot']))
    await pad_press(pg, PB_DOWN); s = await st(pg)
    check('fidbek pad: D-pad w dol ze zrzutu na pole sesji', s['focus'] == 'fb-session', s['focus'])
    await pad_press(pg, PB_A); s1 = await st(pg); await pad_press(pg, PB_A); s2 = await st(pg)
    check('fidbek pad: A na polu sesji wlacza i wylacza je', s1['session'] == 'true' and s2['session'] == 'false', (s1['session'], s2['session']))
    await pad_press(pg, PB_UP); await pad_press(pg, PB_LEFT); await pad_press(pg, PB_UP); s = await st(pg)
    f = await pg.evaluate(FB_FOCUS)
    check('fidbek pad: D-pad w gore wraca do pola tekstowego (obrys 4 px)', s['focus'] == 'fb-text' and f['w'] == '4px' and f['off'] == '2px', (s['focus'], f))

    # screenshot preview: Y opens (from anywhere) full-screen, A toggles attaching, B / Y closes and returns focus to the thumbnail; the rest of the pad does nothing in the preview
    await pad_press(pg, PB_Y)
    pv = await pg.evaluate("""() => { const p = document.getElementById('fb-preview'), i = document.getElementById('fb-preview-img'), r = p.getBoundingClientRect(), ir = i.getBoundingClientRect();
      return { shown: !p.hidden && p.getClientRects().length > 0, w: Math.round(r.width), h: Math.round(r.height), src: i.src.slice(0, 22), imgW: Math.round(ir.width), imgH: Math.round(ir.height), hint: p.querySelector('.fb-preview-hint').textContent }; }""")
    check('fidbek podglad: Y z pola otwiera zrzut na calym ekranie 1280x800 (obraz w calosci, podpowiedz A i B)', pv['shown'] and pv['w'] == 1280 and pv['h'] == 800 and pv['src'].startswith('data:') and pv['imgW'] > 600 and pv['imgH'] > 380 and 'A' in pv['hint'] and 'B' in pv['hint'], pv)
    await fb_shot(pg, '1b-podglad-zrzutu')
    await pad_press(pg, PB_MENU); await pad_press(pg, PB_X); await pad_press(pg, PB_DOWN); s = await st(pg)
    check('fidbek podglad: ≡ (wyslij), X (klawiatura) i d-pad nie dzialaja za podgladem', s['sent'] == [] and not s['kb'] and s['focus'] == 'fb-text' and not (await pg.evaluate("document.getElementById('fb-preview').hidden")), s)
    await pad_press(pg, PB_A); sa = await pg.evaluate("[document.getElementById('fb').dataset.shot, document.getElementById('fb-preview-state').textContent]")
    await pad_press(pg, PB_A); sb = await pg.evaluate("[document.getElementById('fb').dataset.shot, document.getElementById('fb-preview-state').textContent]")
    check('fidbek podglad: A w podgladzie przelacza "Zalacz do uwagi" tak/nie (napis w podgladzie i stan formularza)', sa == ['off', 'nie'] and sb == ['on', 'tak'], (sa, sb))
    await pad_press(pg, PB_B); s = await st(pg)
    check('fidbek podglad: B zamyka podglad, nie zamyka okna, fokus wraca na miniature', await pg.evaluate("document.getElementById('fb-preview').hidden") and s['closed'] == 0 and s['focus'] == 'fb-shot', s)
    await pad_press(pg, PB_Y); opened = not (await pg.evaluate("document.getElementById('fb-preview').hidden")); await pad_press(pg, PB_Y)
    check('fidbek podglad: Y otwiera i drugi raz zamyka podglad', opened and await pg.evaluate("document.getElementById('fb-preview').hidden"))
    await pad_press(pg, PB_DOWN); await pad_press(pg, PB_DOWN); s = await st(pg)
    check('fidbek pad: D-pad w dol z miniatury przez sesje wchodzi do przyciskow (Pisz)', s['focus'] == 'fb-type', s['focus'])
    rs = []
    for _ in range(4): await pad_press(pg, PB_RIGHT); rs.append((await st(pg))['focus'])
    await pad_press(pg, PB_LEFT); rs.append((await st(pg))['focus'])
    check('fidbek pad: lewo/prawo miedzy przyciskami z zatrzymaniem na brzegu', rs == ['fb-rec', 'fb-send', 'fb-cancel', 'fb-cancel', 'fb-send'], rs)
    await pg.evaluate("document.getElementById('fb-text').focus()")

    # View+≡ = dictation (toggle): live text in grey italics in the field, after the second chord ordinary type + appended text, focus in the field; the chord does NOT send the note
    await pad_chord(pg, [PB_VIEW, PB_MENU])
    ok = await until(pg, "document.getElementById('fb').dataset.live === 'on' && document.getElementById('fb-ghost-live').textContent.indexOf('jest') >= 0")
    g = await pg.evaluate("""() => { const gl = document.getElementById('fb-ghost-live'), t = document.getElementById('fb-text'), lab = getComputedStyle(document.getElementById('fb-hint')).color, r = gl.getBoundingClientRect(), f = document.getElementById('fb-text').getBoundingClientRect();
      return { italic: getComputedStyle(gl).fontStyle, color: getComputedStyle(gl).color, label: lab, txt: gl.textContent, inField: r.left >= f.left && r.right <= f.right && r.top >= f.top && r.bottom <= f.bottom,
        textTransparent: getComputedStyle(t).color === 'rgba(0, 0, 0, 0)', rec: document.getElementById('fb-rec-label').textContent, pressed: document.getElementById('fb-rec').getAttribute('aria-pressed'), value: t.value }; }""")
    check('fidbek: View+≡ zaczyna dyktowanie = tekst na zywo szara kursywa w polu (przycisk "Zakoncz")', ok and g['italic'] == 'italic' and g['color'] == g['label'] and g['inField'] and g['textTransparent'] and g['rec'] == 'Zakończ' and g['pressed'] == 'true' and g['value'] == '', g)
    await fb_shot(pg, '3-nagrywanie')
    await pad_chord(pg, [PB_VIEW, PB_MENU])
    ok = await until(pg, "document.getElementById('fb').dataset.live === 'off' && document.getElementById('fb-text').value.length > 5", 6000)
    g = await pg.evaluate("""() => { const t = document.getElementById('fb-text'), cs = getComputedStyle(t); return { value: t.value, color: cs.color, focus: document.activeElement.id, ghost: document.getElementById('fb-ghost').textContent, label: document.getElementById('fb-rec-label').textContent }; }""")
    s = await st(pg)
    check('fidbek: po wyniku tekst wraca do zwyklego pisma i jest dopisany do pola, fokus w polu, akord nic nie wyslal', ok and g['color'] != 'rgba(0, 0, 0, 0)' and g['ghost'] == '' and g['focus'] == 'fb-text' and s['sent'] == [] and s['state'] == 'form', (g, s['sent']))
    await pg.wait_for_timeout(3000)   # mock: the state returns to idle after ~2.8 s
    check('fidbek: przycisk wraca do "Dyktuj"', await pg.evaluate("document.getElementById('fb-rec-label').textContent") == 'Dyktuj')
    await pad_press(pg, PB_VIEW); s = await st(pg)
    check('fidbek pad: samo View nic nie robi (ani nagrywania, ani wysylki)', s['live'] != 'on' and s['sent'] == [] and s['state'] == 'form', s)
    await ctx.close()

    # Menu pressed BEFORE View (reverse chord order) does not send either, it only dictates
    ctx, pg = await fb_page(b)
    await pg.fill('#fb-text', 'Tekst, ktory nie moze zostac wyslany przez akord')
    await pg.evaluate("window.__pad.buttons[9] = { pressed: true, touched: true, value: 1 }"); await pg.wait_for_timeout(80)
    await pg.evaluate("window.__pad.buttons[8] = { pressed: true, touched: true, value: 1 }"); await pg.wait_for_timeout(120)
    await pg.evaluate("window.__pad.buttons[9] = { pressed: false, touched: false, value: 0 }"); await pg.wait_for_timeout(80)
    await pg.evaluate("window.__pad.buttons[8] = { pressed: false, touched: false, value: 0 }"); await pg.wait_for_timeout(100)
    ok = await until(pg, "document.getElementById('fb').dataset.live === 'on'"); s = await st(pg)
    check('fidbek pad: Menu przed View i puszczone pierwsze = dyktowanie, bez wysylki', ok and s['sent'] == [] and s['state'] == 'form', s)
    await ctx.close()

    # ---- on-screen keyboard: X (or A in the field) opens the shared overlay, the card moves up and nothing is covered ----
    ctx, pg = await fb_page(b)
    await pad_press(pg, PB_X)
    ok = await until(pg, "Keyboard.isOpen()")
    k0 = await pg.evaluate("document.activeElement.textContent")
    hints = await pg.evaluate("[...document.querySelectorAll('.kbd-key .kbd-pad')].map(e => e.textContent).join(' ')")
    dock = await pg.evaluate("""() => { const d = document.querySelector('.kbd-dock').getBoundingClientRect(), k = document.querySelector('.kbd-key'), kc = getComputedStyle(k), pk = document.querySelector('.kbd-key .kbd-pad'), c = document.getElementById('fb').getBoundingClientRect();
      return { fixed: getComputedStyle(document.querySelector('.kbd-dock')).position, bottom: Math.round(d.bottom), top: Math.round(d.top), cardTop: Math.round(c.top), cardBottom: Math.round(c.bottom), keyH: kc.height, radius: kc.borderTopLeftRadius,
        pk: !!pk && !document.querySelector('.kbd-hints'), multi: !!document.querySelector('.kbd-preview.is-multi'), opts: document.getElementById('fb-opts').getClientRects().length }; }""")
    check('fidbek klawiatura: X otwiera wspolna klawiature od razu (dolna nakladka, klawisze 56 px, przyciski pada na klawiszach zamiast podpowiedzi)', ok and dock['fixed'] == 'fixed' and dock['bottom'] == 800 and dock['keyH'] == '56px' and dock['radius'] == '16px' and dock['pk'] and hints.split() == ['L1', 'X', 'R1', 'Y', 'L2', 'R2', 'B'] and dock['multi'], (dock, hints))
    check('fidbek klawiatura: karta przesuwa sie do gory i konczy sie nad klawiatura (opcje schowane)', dock['cardTop'] <= 20 and dock['cardBottom'] <= dock['top'] and dock['opts'] == 0, dock)
    await deck_fit(pg, 'fidbek-klawiatura', problems); await fb_shot(pg, '2-klawiatura')
    await pad_press(pg, PB_RIGHT); k1 = await pg.evaluate("document.activeElement.textContent")
    check('fidbek klawiatura: d-pad rusza fokus po klawiszach', k1 != k0, (k0, k1))
    await pad_press(pg, PB_A); await pad_press(pg, PB_A); await pad_press(pg, PB_A)
    v3 = await pg.evaluate("document.getElementById('fb-text').value")
    await pad_press(pg, PB_Y); v4 = await pg.evaluate("document.getElementById('fb-text').value")
    await pad_press(pg, PB_X); v5 = await pg.evaluate("document.getElementById('fb-text').value")
    check('fidbek klawiatura: A wpisuje klawisz, Y spacja, X usuwa (pole dostaje zdarzenia input)', len(v3) == 3 and len(set(v3)) == 1 and v4 == v3 + ' ' and v5 == v3, (v3, v4, v5))
    await pad_press(pg, PB_MENU); s = await st(pg)
    check('fidbek klawiatura: przy otwartej klawiaturze ≡ nie wysyla, Y nie otwiera podgladu, okno zostaje', s['state'] == 'form' and s['shot'] == 'on' and s['sent'] == [] and s['closed'] == 0 and s['kb']
          and await pg.evaluate("document.getElementById('fb-preview').hidden"), s)
    await pad_press(pg, PB_R1); lay = await pg.evaluate("document.querySelector('.kbd-key').textContent")
    await pad_press(pg, PB_R1); lay2 = await pg.evaluate("document.querySelector('.kbd-key').textContent")
    check('fidbek klawiatura: R1 przelacza litery/cyfry i znaki (jak w padnav.js)', lay == '1' and lay2 != '1', (lay, lay2))
    for _ in range(5): await pad_press(pg, PB_A, 60)
    n0 = len(await pg.evaluate("document.getElementById('fb-text').value"))
    await fb_hold(pg, PB_X, 800); n1 = len(await pg.evaluate("document.getElementById('fb-text').value"))
    check('fidbek klawiatura: przytrzymany X powtarza usuwanie po 400 ms co 120 ms', n0 - n1 >= 3, (n0, n1))
    await pg.evaluate("document.getElementById('fb-text').value = ''")
    await pad_press(pg, PB_B)
    s = await st(pg)
    c = await pg.evaluate("(() => { const r = document.getElementById('fb').getBoundingClientRect(); return [Math.round(r.top + r.height / 2), document.getElementById('fb-opts').getClientRects().length]; })()")
    check('fidbek klawiatura: B zamyka klawiature (fokus wraca do pola), karta wraca na srodek, okno zostaje', not s['kb'] and s['focus'] == 'fb-text' and s['closed'] == 0 and abs(c[0] - 400) <= 1 and c[1] > 0, (s, c))
    await pad_press(pg, PB_Y); pvo = not (await pg.evaluate("document.getElementById('fb-preview').hidden")); await pad_press(pg, PB_B)
    check('fidbek klawiatura: po zamknieciu globalne Y znow otwiera podglad zrzutu', pvo, pvo)
    await pad_press(pg, PB_B); s = await st(pg)
    check('fidbek pad: B poza klawiatura = Anuluj (fidbek_close raz, bez wysylki)', s['closed'] == 1 and s['sent'] == [], s)
    check('fidbek: brak bledow JS (formularz, pad, klawiatura)', not pg.errs, pg.errs); await ctx.close()

    ctx, pg = await fb_page(b)
    await pg.evaluate("document.getElementById('fb-text').focus()"); await pad_press(pg, PB_A); await pg.wait_for_timeout(100)
    await pg.keyboard.press('Escape'); s = await st(pg)
    check('fidbek klawiatura: Esc najpierw zamyka klawiature, nie okno', not s['kb'] and s['closed'] == 0, s)
    await pg.keyboard.press('Escape'); s = await st(pg)
    check('fidbek: Esc bez klawiatury = Anuluj', s['closed'] == 1, s)
    await ctx.close()

    # touch/mouse on a keyboard key types the character
    ctx, pg = await fb_page(b)
    await pg.evaluate("document.getElementById('fb-text').focus()"); await pad_press(pg, PB_A); await pg.wait_for_timeout(100)
    await pg.evaluate("[...document.querySelectorAll('.kbd-key')].find(k => k.textContent === 'q').click()")
    check('fidbek klawiatura: dotyk na klawiszu wpisuje znak', await pg.evaluate("document.getElementById('fb-text').value") == 'q')
    await ctx.close()

    # ---- background sending: ≡ hands the note over, the window closes at once (the daemon will show the result in a notification) ----
    ctx, pg = await fb_page(b)
    await pad_press(pg, PB_MENU); s = await st(pg)
    check('fidbek: ≡ przy pustej uwadze nie wysyla (komunikat), formularz zostaje', s['state'] == 'form' and 'za krótka' in s['msg'] and s['msgKind'] == 'error' and s['sent'] == [], s)
    await pg.fill('#fb-text', 'Przykładowa uwaga do fidbeku'); await fb_shot_off(pg)   # screenshot: no
    await pad_press(pg, PB_MENU)
    ok = await until(pg, "document.getElementById('fb').dataset.state === 'sent'", 3000); s = await st(pg)
    ctr = await pg.evaluate("""() => { const t = document.getElementById('fb-result-title').getBoundingClientRect(); return { cx: Math.round((t.left + t.right) / 2), form: document.getElementById('fb-form').getClientRects().length, acts: document.getElementById('fb-actions').getClientRects().length }; }""")
    check('fidbek wysylka: po ≡ krotkie "✓ Wyslano" (wynik przyjdzie w powiadomieniu), bez formularza i przyciskow', ok and s['title'] == '✓ Wysłano' and 'powiadomieniu' in s['detail'] and ctr['form'] == 0 and ctr['acts'] == 0 and abs(ctr['cx'] - 640) < 3, (s, ctr))
    check('fidbek wysylka: prosba niesie tekst, zrzut "nie" (ustawione w podgladzie) i sesje "nie"', s['sent'] == [['Przykładowa uwaga do fidbeku', False, False]], s['sent'])
    await deck_fit(pg, 'fidbek-wyslano', problems); await fb_shot(pg, '4-wyslano')
    ok = await until(pg, "window.__closed === 1", 2500)
    m = await pg.evaluate("window.__fbMarkers")
    check('fidbek wysylka: okno zamyka sie samo zaraz po wysylce (bez czekania na tiket), znacznik dla demona', ok and m == ['1794150000-deck-aa11bb'], (ok, m))
    await pg.wait_for_timeout(1200); s = await st(pg)
    check('fidbek wysylka: zamkniecie tylko raz', s['closed'] == 1, s['closed'])
    check('fidbek: brak bledow JS (wysylka)', not pg.errs, pg.errs); await ctx.close()

    # the "uruchom sesje" (start session) field: the request carries sesja = true; B in the "Wyslano" (Sent) state does not close a second time
    ctx, pg = await fb_page(b)
    await pg.fill('#fb-text', 'Uwaga, ktora od razu idzie do sesji'); await pg.click('#fb-session'); await pg.click('#fb-send')
    ok = await until(pg, "document.getElementById('fb').dataset.state === 'sent'", 3000); s = await st(pg)
    check('fidbek wysylka: z wlaczonym polem sesji prosba niesie sesja = true (zrzut "tak"), komunikat wspomina sesje', ok and s['sent'] == [['Uwaga, ktora od razu idzie do sesji', True, True]] and 'sesja' in s['detail'], (s['sent'], s['detail']))
    await pad_press(pg, PB_B); await until(pg, "window.__closed >= 1", 2500); await pg.wait_for_timeout(1200); s = await st(pg)
    check('fidbek wysylka: B po wysylce zamyka od razu, ale tylko raz', s['closed'] == 1, s['closed'])
    await ctx.close()

    # request write error (no library folder): a message in the window, the text stays, B leaves
    ctx, pg = await fb_page(b, '?ui=deck&fidbek=nolib')
    await pg.fill('#fb-text', 'Uwaga, ktorej nie da sie zapisac'); await pad_press(pg, PB_MENU)
    ok = await until(pg, "document.getElementById('fb-msg').textContent.indexOf('folderu') >= 0", 3000); await pg.wait_for_timeout(1300); s = await st(pg)
    check('fidbek wysylka: blad zapisu = komunikat w oknie, formularz z tekstem zostaje, bez zamykania', ok and s['state'] == 'form' and s['msgKind'] == 'error' and s['text'] == 'Uwaga, ktorej nie da sie zapisac' and s['closed'] == 0, s)
    await deck_fit(pg, 'fidbek-blad-zapisu', problems); await fb_shot(pg, '5-blad-zapisu')
    await pad_press(pg, PB_B); s = await st(pg)
    check('fidbek wysylka: po bledzie B zamyka okno', s['closed'] == 1, s['closed'])
    await ctx.close()

    # ---- review of recent tickets (holding the shortcut): without the form, proposals right away; ≡ approves, B rejects ----
    PROP_TRACK = """(() => { window.__approved = []; const a = Bridge.fidbekApprove; Bridge.fidbekApprove = (id, c, se) => { window.__approved.push([id, c, !!se]); return a(id, c, se); }; })()"""
    PROP_STATE = """() => { const q = (s) => document.querySelector(s), vis = (el) => !!el && el.getClientRects().length > 0, rows = [...document.querySelectorAll('.fb-prop')];
      return { state: q('#fb').dataset.state, rows: rows.map(r => r.getAttribute('aria-checked') === 'true'), titles: rows.map(r => r.querySelector('.fb-prop-title').textContent), kinds: rows.map(r => r.querySelector('.fb-prop-kind').textContent),
        focusIdx: rows.indexOf(document.activeElement), focus: document.activeElement.id || document.activeElement.className, lead: q('#fb-prop-lead').textContent, msg: q('#fb-prop-msg').textContent,
        btns: [...document.querySelectorAll('#fb-actions .fb-btn')].filter(vis).map(b => b.querySelector('kbd').textContent + ' ' + b.querySelector('span').textContent),
        title: q('#fb-result-title').textContent, tickets: [...document.querySelectorAll('#fb-tickets li')].map(li => li.textContent), listVisible: vis(q('#fb-tickets')),
        approved: window.__approved, closed: window.__closed, scrollH: document.documentElement.scrollHeight }; }"""
    ctx, pg = await fb_page(b, '?ui=deck&fidbek=przeglad', init="window.DIKTILO_FB_CLOSE_S = 2", ready='waiting')
    await pg.evaluate(PROP_TRACK)
    r0 = await pg.evaluate("({ mode: document.getElementById('fb').dataset.mode, title: document.querySelector('.fb-title').textContent, form: !!document.getElementById('fb-form').getClientRects().length })")
    check('fidbek przeglad: tryb bez formularza, tytul "Przeglad tiketow"', r0['mode'] == 'review' and r0['title'] == 'Przegląd tiketów' and not r0['form'], r0)
    ok = await until(pg, "document.getElementById('fb').dataset.state === 'proposals'", 6000); await pg.wait_for_timeout(150)
    p1 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: od razu propozycje uwagi (3, zaznaczone), przyciski ≡ "Zaloz tikety (3)" i B "Odrzuc"', ok and p1['rows'] == [True, True, True] and p1['kinds'] == ['Błąd', 'Pomysł', 'Uwaga']
          and p1['titles'][0] == '1. Przycisk Pobierz jest za mały' and 'powstały 3 tikety' in p1['lead'] and p1['btns'] == ['≡ Załóż tikety (3)', 'B Odrzuć'] and p1['focusIdx'] == 0, p1)
    await deck_fit(pg, 'fidbek-przeglad', problems); await fb_shot(pg, '6-przeglad')
    await pad_press(pg, PB_A); p2 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: A odznacza propozycje, przycisk pokazuje "Zaloz wybrane (2)"', p2['rows'] == [False, True, True] and p2['btns'][0] == '≡ Załóż wybrane (2)', p2)
    await pad_press(pg, PB_DOWN); await pad_press(pg, PB_DOWN); p3 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: d-pad w dol schodzi po wierszach', p3['focusIdx'] == 2, p3['focusIdx'])
    await pad_press(pg, PB_Y); p4 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: Y zaznacza wszystko, gdy cos jest odznaczone', p4['rows'] == [True, True, True], p4['rows'])
    await pad_press(pg, PB_UP); await pad_press(pg, PB_A); p5 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: d-pad w gore i A odznaczaja srodkowa propozycje', p5['rows'] == [True, False, True] and p5['focusIdx'] == 1, p5)
    await pad_press(pg, PB_DOWN); await pad_press(pg, PB_DOWN); p6 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: z ostatniej propozycji d-pad w dol przechodzi na pole sesji', p6['focusIdx'] == -1 and p6['focus'] == 'fb-session', (p6['focusIdx'], p6['focus']))
    await pad_press(pg, PB_A); await pad_press(pg, PB_MENU)
    ok = await until(pg, "document.getElementById('fb').dataset.state === 'done'", 8000); p7 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: ≡ zatwierdza wybrane (0 i 2) z sesja = true i pokazuje liste zalozonych tiketow', ok and p7['approved'] == [['1794150000-deck-aa11bb', [0, 2], True]] and p7['title'] == '✓ Tikety gotowe (2)'
          and p7['tickets'] == ['TASK-77Przycisk Pobierz jest za mały', 'TASK-78Tło ekranu jest zbyt jasne wieczorem'] and p7['listVisible'], p7)
    await deck_fit(pg, 'fidbek-tikety-gotowe', problems); await fb_shot(pg, '6b-tikety-gotowe')
    await pg.wait_for_timeout(2600)
    check('fidbek przeglad: po sukcesie okno zamyka sie samo po odliczeniu (fidbek_close raz)', (await pg.evaluate(PROP_STATE))['closed'] == 1)
    check('fidbek przeglad: brak bledow JS', not pg.errs, pg.errs); await ctx.close()

    ctx, pg = await fb_page(b, '?ui=deck&fidbek=przeglad', ready='waiting')
    await pg.evaluate(PROP_TRACK)
    await until(pg, "document.getElementById('fb').dataset.state === 'proposals'", 6000); await pg.wait_for_timeout(150)
    await pad_press(pg, PB_Y); await pad_press(pg, PB_MENU); p8 = await pg.evaluate(PROP_STATE)
    check('fidbek przeglad: bez zaznaczenia ≡ nie zatwierdza, jest komunikat', p8['state'] == 'proposals' and p8['rows'] == [False, False, False] and 'Zaznacz' in p8['msg'] and p8['approved'] == [], p8)
    await pad_press(pg, PB_B)
    p11 = await pg.evaluate("({ closed: window.__closed, dismissed: window.__fbDismissed, approved: window.__approved })")
    check('fidbek przeglad: B odrzuca uwage (fidbek_dismiss) i zamyka okno', p11['dismissed'] == ['1794150000-deck-aa11bb'] and p11['closed'] == 1 and p11['approved'] == [], p11)
    await ctx.close()

    # ---- no screenshot: the toggle is disabled, sending without a screenshot works the same ----
    ctx, pg = await fb_page(b, '?ui=deck&fidbek=noshot')
    await pad_press(pg, PB_Y)
    g = await pg.evaluate("[document.getElementById('fb-shot-toggle').disabled, document.getElementById('fb-shot-toggle').getAttribute('aria-checked'), document.getElementById('fb-shot-none').textContent, document.getElementById('fb-bg').getAttribute('src')]")
    check('fidbek: bez zrzutu miniatura pokazuje "Brak zrzutu", przelacznik wylaczony i na "nie", tlo bez obrazu', g == [True, 'false', 'Brak zrzutu', None] and (await st(pg))['shot'] == 'off', g)
    await deck_fit(pg, 'fidbek-bez-zrzutu', problems)
    await pad_press(pg, PB_DOWN); s = await st(pg)
    check('fidbek pad: bez zrzutu D-pad w dol z pola od razu na pole sesji', s['focus'] == 'fb-session', s['focus'])
    await pg.fill('#fb-text', 'Uwaga bez zrzutu ekranu'); await pad_press(pg, PB_MENU)
    ok = await until(pg, "window.__closed === 1", 3000); s = await st(pg)
    check('fidbek: bez zrzutu wysylka dziala tak samo (zrzut "nie"), okno sie zamyka', ok and s['sent'] == [['Uwaga bez zrzutu ekranu', False, False]], s['sent'])
    await ctx.close()

    # ---- desktop (without ?ui=deck): the window itself is a 900x640 popup — the card fills it with no background; keyboard shortcuts stay ----
    ctx = await b.new_context(viewport={'width': 900, 'height': 640})
    await ctx.add_init_script(FAKE_PAD)
    pg = await ctx.new_page(); pg.errs = []
    pg.on('pageerror', lambda e: pg.errs.append('PAGEERR ' + str(e)))
    await pg.goto(U + 'fidbek.html?ui=desktop'); await pg.wait_for_selector('#fb[data-state="form"]'); await pg.wait_for_timeout(300); await pg.evaluate(FB_TRACK)
    s = await st(pg)
    d = await pg.evaluate("""() => { const c = document.getElementById('fb').getBoundingClientRect(), out = [...document.querySelectorAll('#fb button, #fb textarea')].filter(e => e.getClientRects().length).filter(e => { const r = e.getBoundingClientRect(); return r.left < 0 || r.top < 0 || r.right > innerWidth || r.bottom > innerHeight; }).map(e => e.id);
      return { w: Math.round(c.width), h: Math.round(c.height), bg: getComputedStyle(document.getElementById('fb-backdrop')).display, scroll: document.documentElement.scrollHeight > innerHeight, out: out }; }""")
    check('fidbek pulpit: karta wypelnia okno 900x640 bez tla i bez przewijania, wszystko w oknie', d['w'] == 900 and d['h'] == 640 and d['bg'] == 'none' and not d['scroll'] and d['out'] == [], d)
    check('fidbek pulpit: fokus startowy w polu tekstowym, te same cztery przyciski, skroty w title', s['focus'] == 'fb-text' and s['btns'] == ['X Pisz', 'View+≡ Dyktuj', '≡ Wyślij', 'B Anuluj']
          and await pg.evaluate("[document.getElementById('fb-rec').title, document.getElementById('fb-send').title, document.getElementById('fb-cancel').title]") == ['Dyktuj (View + Menu, F2)', 'Wyślij w tle (Menu, Ctrl + Enter)', 'Anuluj (B, Esc)'], s)
    await fb_shot(pg, '7-pulpit')
    await pg.keyboard.press('F2'); await pg.wait_for_timeout(120)
    rec = await pg.evaluate("document.getElementById('fb-rec-label').textContent")
    await pg.keyboard.press('F2'); await until(pg, "document.getElementById('fb-rec-label').textContent === 'Dyktuj'", 8000)
    await pg.focus('#fb-text'); await pg.keyboard.type('ab'); await pg.keyboard.press('Control+Enter'); await pg.wait_for_timeout(100); s = await st(pg)
    check('fidbek pulpit: F2 dyktuje (Zakoncz), Ctrl+Enter wysyla (za krotka uwaga = komunikat)', rec == 'Zakończ' and s['state'] == 'form' and 'za krótka' in s['msg'], (rec, s['msg']))
    await pg.keyboard.type('c i dalej'); await pg.keyboard.press('Control+Enter')
    ok = await until(pg, "document.getElementById('fb').dataset.state === 'sent'", 3000)
    check('fidbek pulpit: Ctrl+Enter wysyla poprawna uwage', ok and (await st(pg))['sent'][0][0] == 'abc i dalej', (await st(pg))['sent'])
    check('fidbek pulpit: brak bledow JS', not pg.errs, pg.errs)
    await ctx.close()

    # ---- the "no pending note" state (Tauri with a stub): centered, self-closing ----
    ctx, pg = await fb_page(b, '?ui=deck', init="window.__TAURI__ = { core: { invoke: async (cmd) => cmd === 'fidbek_pending' ? { active: false } : null }, event: { listen: async () => () => {} } };", ready='inactive')
    s = await st(pg)
    check('fidbek: brak oczekujacej uwagi = wysrodkowany stan z Zamknij, bez formularza i klawiatury', s['title'] == 'Brak oczekującej uwagi' and s['btns'] == ['B Zamknij'] and s['ctx'] is None, s)
    await deck_fit(pg, 'fidbek-nieaktywny', problems)
    await ctx.close()

    check('fidbek: kazdy stan miesci sie w 1280x800 bez przewijania i bez uciętych elementow', not problems, problems)

    # ---- on-screen keyboard: styles from a separate css/keyboard.css (deck.css no longer has them), the main app unchanged ----
    ctx, pg = await deck_page(b, 'history'); await pg.wait_for_selector('.hrow')   # keyboard opened directly via the API (the gamepad in the main app is tested by pad_tests)
    ln = await pg.evaluate("""async () => ({ links: [...document.querySelectorAll('link[rel=stylesheet]')].map(l => l.getAttribute('href')), deck: (await (await fetch('css/deck.css')).text()).includes('.kbd-'), kb: (await (await fetch('css/keyboard.css')).text()).includes('.kbd-dock') })""")
    check('klawiatura: style .kbd-* w css/keyboard.css ladowanym przez index.html i fidbek.html, nie w deck.css', 'css/keyboard.css' in ln['links'] and not ln['deck'] and ln['kb'], ln)
    await pg.evaluate("Keyboard.open(document.getElementById('hist-search'))"); await pg.wait_for_timeout(150)
    dock = await pg.evaluate("""() => { const d = document.querySelector('.kbd-dock').getBoundingClientRect(), k = document.querySelector('.kbd-key'), kc = getComputedStyle(k), pk = document.querySelector('.kbd-key .kbd-pad');
      return { fixed: getComputedStyle(document.querySelector('.kbd-dock')).position, bottom: Math.round(d.bottom), keyH: kc.height, radius: kc.borderTopLeftRadius, pk: !!pk && !document.querySelector('.kbd-hints') }; }""")
    check('klawiatura: glowna aplikacja wyglada jak dotad po przeniesieniu CSS (nakladka dolna, klawisze 56 px, przyciski pada na klawiszach)', dock['fixed'] == 'fixed' and dock['bottom'] == 800 and dock['keyH'] == '56px' and dock['radius'] == '16px' and dock['pk'], dock)
    await ctx.close()

# ---------- Vocabulary and replacements (TASK-59.9, choice/slownik-linux 66.8) ----------
DSHOTS = '/tmp/claude-1000/shots_slownik'
async def dcfg(pg, key):
    return await pg.evaluate("Bridge.getConfig().then(c => c['%s'])" % key)

async def dict_open(pg, tab=2):
    await pg.click(f'.modes-head .deck-tab >> nth={tab}'); await pg.wait_for_selector('.deck-tabpanel:not([hidden]) .dict'); await pg.wait_for_timeout(250)

async def dclick(pg, sel):
    """Klik w element na dalszej stronie Deck.paged: najpierw fokus (przelacza strone), dopiero potem klik (Playwright nie przewinie widoku overflow:hidden)."""
    await pg.locator(sel).first.focus(); await pg.wait_for_timeout(120); await pg.locator(sel).first.click(); await pg.wait_for_timeout(60)

async def dict_err(pg, sel='.dict-add'):
    return await pg.evaluate("(sel) => { const e = document.querySelector(sel + ' .field-error:not([hidden])'); return e ? e.textContent : null; }", sel)

async def deck_dict_tests(b, problems):
    ctx, pg = await deck_page(b, 'modes'); await pg.wait_for_selector('.mode-tile')
    # (1) the third tab, arrows
    names = await pg.evaluate("[...document.querySelectorAll('.modes-head .deck-tab')].map(x => x.textContent)")
    await pg.evaluate("document.querySelector('.deck-tab[aria-selected=true]').focus()")
    await pg.keyboard.press('ArrowRight'); await pg.wait_for_timeout(250); await pg.keyboard.press('ArrowRight'); await pg.wait_for_timeout(300)
    r = await pg.evaluate("""() => ({ foc: document.activeElement.textContent, sel: [...document.querySelectorAll('.deck-tab')].map(x => x.getAttribute('aria-selected')),
      hidden: [...document.querySelectorAll('.deck-tabpanel')].map(x => x.hidden), dict: !!document.querySelector('.deck-tabpanel:not([hidden]) .dict') })""")
    await pg.keyboard.press('ArrowRight'); await pg.wait_for_timeout(150)
    r2 = await pg.evaluate("[document.activeElement.id, document.querySelector('.deck-tab[aria-selected=true]').textContent]")
    await pg.evaluate("document.querySelector('.deck-tab[aria-selected=true]').focus()"); await pg.keyboard.press('ArrowLeft'); await pg.wait_for_timeout(250)
    r3 = await pg.evaluate("document.querySelector('.deck-tab[aria-selected=true]').textContent")
    check('slownik deck: trzecia zakladka "Slownik" na pasku (po Celach zapisu), strzalki w prawo ×2 ja wlaczaja, w lewo wraca',
          names == ['Tryby', 'Cele zapisu', 'Słownik'] and r['foc'] == 'Słownik' and r['sel'] == ['false', 'false', 'true'] and r['hidden'] == [True, True, False] and r['dict']
          and r3 == 'Cele zapisu', (names, r, r2, r3))
    await dict_open(pg)
    # (2) one list with badges
    r = await pg.evaluate("""() => { const q = (s) => [...document.querySelectorAll('.dict ' + s)], first = document.querySelector('.dict-list > li');
      return { lists: q('ul.dict-list').length, kinds: q('.dict-row .dict-kind').map(x => x.textContent), first: first.classList.contains('dict-add'), heads: q('.dict-list .section-title, .dict-list h2, .dict-list h3').length,
        inputs: [...first.querySelectorAll('input')].map(x => x.placeholder), addBtn: document.getElementById('dict-add-btn').textContent.trim(), search: document.getElementById('dict-search').getAttribute('aria-label'),
        rep: q('.dict-row[data-kind=repl] .dict-main').map(x => x.getAttribute('aria-label')), repX: q('.dict-row[data-kind=repl] .icon-btn').length, repEdit: q('.dict-row[data-kind=repl] .dict-main svg').length,
        termX: q('.dict-row[data-kind=term] .icon-btn').map(x => x.getAttribute('aria-label')), warn: q('.dict-warn').length, count: document.querySelector('.dict-count').textContent,
        gate: document.getElementById('gate-dict').getAttribute('aria-checked'), flag: localStorage.getItem('diktilo.feature.dictionary') }; }""")
    check('slownik deck: JEDNA lista z odznakami zamiana/termin, bez naglowkow sekcji; pierwszy wiersz = pola dodawania; zamiana "oryginal → zamiennik ✎", termin z ✕; brak paska ostrzezenia (sa tryby z LLM)',
          r['lists'] == 1 and r['kinds'] == ['zamiana', 'zamiana', 'termin', 'termin', 'termin'] and r['first'] and r['heads'] == 0 and r['inputs'] == ['Oryginał lub termin', 'Zamiennik (puste = termin)'] and r['addBtn'] == 'Dodaj termin'
          and r['search'] == 'Szukaj w słowniku' and r['rep'] == ['Edytuj zamianę: kopiuj, kopi uj na Kopiuj', 'Edytuj zamianę: ibn chaldun na Ibn Chaldūn'] and r['repX'] == 0 and r['repEdit'] == 2
          and r['termX'] == ['Usuń termin: Herdr', 'Usuń termin: KOReader', 'Usuń termin: Syncthing'] and r['warn'] == 0 and r['count'] == 'Razem: 5' and r['gate'] == 'true' and r['flag'] == '1', r)
    await pg.screenshot(path=DSHOTS + '/deck-lista.png')
    await deck_pages(pg, 'slownik-lista', problems, '.deck-tabpanel:not([hidden])')
    # (3) a row of fields: empty replacement = term, non-empty = replacement
    await pg.fill('#dict-add-orig', 'Tauri'); await pg.wait_for_timeout(60)
    lab1 = await pg.evaluate("document.getElementById('dict-add-btn').textContent.trim()")
    await pg.click('#dict-add-btn'); await pg.wait_for_timeout(200)
    v = await dcfg(pg, 'vocabulary')
    r = await pg.evaluate("[document.getElementById('dict-add-orig').value, document.activeElement.id, document.querySelectorAll('.dict-row[data-kind=term]').length, document.querySelector('.toast') && document.querySelector('.toast').textContent]")
    check('slownik deck: pusty zamiennik = TERMIN (przycisk "Dodaj termin"): trafia do vocabulary, pola sie czyszcza, fokus wraca na pole, toast', lab1 == 'Dodaj termin' and v[-1] == 'Tauri' and len(v) == 4 and r[0] == '' and r[1] == 'dict-add-orig' and r[2] == 4 and 'Tauri' in r[3], (lab1, v, r))
    await pg.fill('#dict-add-orig', 'ibm'); await pg.fill('#dict-add-to', 'IBM'); await pg.wait_for_timeout(60)
    lab2 = await pg.evaluate("document.getElementById('dict-add-btn').textContent.trim()")
    await pg.click('#dict-add-btn'); await pg.wait_for_timeout(200)
    rp = await dcfg(pg, 'replacements')
    check('slownik deck: niepusty zamiennik = ZAMIANA (przycisk "Dodaj zamiane"): trafia do replacements, reszta configu (klucze API, hotkey) nietknieta',
          lab2 == 'Dodaj zamianę' and rp[-1] == ['ibm', 'IBM'] and len(rp) == 3 and (await pg.evaluate("Bridge.getConfig().then(c => [c.llm_api_key, c.hotkey, c.model])")) == ['***', 'Ctrl+Alt+Space', 'Systran/faster-whisper-small'], (lab2, rp))
    # (4) in-place editing
    await dclick(pg, '#dict-repl-1'); await pg.wait_for_timeout(150)
    r = await pg.evaluate("""() => { const e = document.querySelector('.dict-edit'); return { vals: [...e.querySelectorAll('input')].map(x => x.value), foc: document.activeElement === e.querySelector('input'), btns: [...e.querySelectorAll('button')].map(x => x.textContent.trim()),
      inPlace: [...document.querySelectorAll('.dict-list > li')].indexOf(e), rows: document.querySelectorAll('.dict-row').length }; }""")
    await pg.screenshot(path=DSHOTS + '/deck-edycja-pola.png')
    check('slownik deck: klik/A na wierszu zamiany = edycja W MIEJSCU (dwa pola z wartosciami, fokus na pierwszym, Zapisz / Anuluj / Usun), reszta wierszy zostaje', r['vals'] == ['ibn chaldun', 'Ibn Chaldūn'] and r['foc'] and r['btns'] == ['Zapisz', 'Anuluj', 'Usuń'] and r['inPlace'] == 2 and r['rows'] == 6, r)
    await pg.fill('.dict-edit input >> nth=1', 'Ibn Chaldūn al-Hadrami'); await pg.click('.dict-edit .btn-primary'); await pg.wait_for_timeout(200)
    rp = await dcfg(pg, 'replacements')
    r = await pg.evaluate("[document.activeElement.id, document.querySelector('#dict-repl-1 .dict-to').textContent, document.querySelectorAll('.dict-edit').length]")
    check('slownik deck: Zapisz w edycji zmienia zamiane w configu, wiersz wraca do widoku z nowym zamiennikiem, fokus na wierszu', rp[1] == ['ibn chaldun', 'Ibn Chaldūn al-Hadrami'] and r == ['dict-repl-1', 'Ibn Chaldūn al-Hadrami', 0], (rp, r))
    await pg.evaluate("document.getElementById('dict-term-0').focus()"); await pg.evaluate("PadNav.dispatch('activate', 'test')"); await pg.wait_for_timeout(200)
    r = await pg.evaluate("[document.querySelectorAll('.dict-edit input').length, document.querySelector('.dict-edit input').value, document.activeElement === document.querySelector('.dict-edit input')]")
    await pg.fill('.dict-edit input', 'Herdr 2'); await pg.click('.dict-edit .btn-primary'); await pg.wait_for_timeout(200)
    v = await dcfg(pg, 'vocabulary')
    check('slownik deck: A (pad) na wierszu terminu = edycja jednym polem; zapis podmienia termin na tym samym miejscu', r == [1, 'Herdr', True] and v[0] == 'Herdr 2' and len(v) == 4, (r, v))
    await dclick(pg, '#dict-term-0'); await pg.fill('.dict-edit input', 'zmiana'); await pg.click('.dict-edit .btn >> text=Anuluj'); await pg.wait_for_timeout(150)
    v0 = (await dcfg(pg, 'vocabulary'))[0]; ae = await pg.evaluate("document.activeElement.id || document.activeElement.className")
    check('slownik deck: Anuluj porzuca edycje (config bez zmian, fokus na wierszu)', v0 == 'Herdr 2' and ae == 'dict-term-0', (v0, ae))
    # (5) deleting
    n0 = len(await dcfg(pg, 'vocabulary'))
    await dclick(pg, '#dict-x-1'); await pg.wait_for_timeout(200)
    v = await dcfg(pg, 'vocabulary')
    check('slownik deck: ✕ przy terminie usuwa go od razu (config, lista, toast); fokus nie ginie', len(v) == n0 - 1 and 'KOReader' not in v and await pg.evaluate("document.querySelectorAll('.dict-row[data-kind=term]').length") == n0 - 1
          and await pg.evaluate("document.activeElement.tagName") != 'BODY', v)
    await dclick(pg, '#dict-repl-2'); await dclick(pg, '.dict-edit .btn-danger'); await pg.wait_for_timeout(200)
    rp = await dcfg(pg, 'replacements')
    check('slownik deck: "Usun" w edycji zamiany usuwa ja z configu', len(rp) == 2 and ['ibm', 'IBM'] not in rp and await pg.evaluate("document.querySelectorAll('.dict-edit').length") == 0, rp)
    # (6) search (ignoring case and diacritics)
    await pg.fill('#dict-add-orig', 'Żółć'); await pg.click('#dict-add-btn'); await pg.wait_for_timeout(200)
    async def found(q):
        await pg.fill('#dict-search', q); await pg.wait_for_timeout(300)
        return await pg.evaluate("[document.querySelectorAll('.dict-row').length, document.querySelector('.dict-count').textContent, !!document.querySelector('.dict-add')]")
    a, bq, c, d = await found('zolc'), await found('ŻÓŁĆ'), await found('IBN'), await found('kopi uj')
    e = await found('xyz'); noRes = await pg.evaluate("document.querySelector('.dict-list .empty').textContent")
    await pg.screenshot(path=DSHOTS + '/deck-szukanie-brak.png')
    await pg.focus('#dict-search'); await pg.keyboard.press('Escape'); await pg.wait_for_timeout(250)
    allr = await pg.evaluate("[document.getElementById('dict-search').value, document.querySelectorAll('.dict-row').length]")
    check('slownik deck: szukanie bez wielkosci liter i diakrytykow (zolc / ŻÓŁĆ → termin "Żółć"; IBN → zamiana; fraza w oryginale), licznik "Pokazano n z m", pusty wynik z komunikatem, wiersz dodawania zostaje, Esc czysci',
          a[0] == 1 and bq[0] == 1 and c[0] == 1 and d[0] == 1 and a[1].startswith('Pokazano 1 z ') and e[0] == 0 and 'Brak wyników' in noRes and e[2] and allr == ['', 6], (a, bq, c, d, e, noRes, allr))
    # (7) validation at the field
    async def bad(orig, to, expect, fld='dict-add-orig'):
        await pg.fill('#dict-add-orig', orig); await pg.fill('#dict-add-to', to); await pg.click('#dict-add-btn'); await pg.wait_for_timeout(120)
        err = await dict_err(pg); inv = await pg.evaluate("[...document.querySelectorAll('.dict-add [aria-invalid=true]')].map(x => x.id)")
        return err is not None and expect in err and inv == [fld], (orig[:12], to[:12], err, inv)
    v0, r0 = await dcfg(pg, 'vocabulary'), await dcfg(pg, 'replacements')
    res = [await bad('', '', 'Wpisz termin'), await bad('x' * 81, '', 'max 80 znaków (jest 81)'), await bad('a\x01b', '', 'znaków sterujących'), await bad('SYNCTHING', '', 'już jest'),
           await bad('a' * 501, 'b', 'oryginał: max 500 znaków'), await bad('ok', 'b' * 2001, 'zamiennik: max 2000 znaków', 'dict-add-to'), await bad('Ibn Chaldun', 'X', 'już istnieje')]
    await pg.screenshot(path=DSHOTS + '/deck-walidacja.png')
    await deck_fit(pg, 'slownik-blad-pola', problems)
    check('slownik deck: bledy walidacji przy polu (pusty, termin 81 znakow, znak sterujacy, duplikat bez wielkosci liter, oryginal 501, zamiennik 2001, duplikat zamiany): komunikat w wierszu + aria-invalid na wlasciwym polu',
          all(x[0] for x in res), [x[1] for x in res if not x[0]])
    check('slownik deck: odrzucone pozycje nie trafiaja do configu', await dcfg(pg, 'vocabulary') == v0 and await dcfg(pg, 'replacements') == r0)
    await pg.fill('#dict-add-orig', 'poprawka'); await pg.wait_for_timeout(80)
    check('slownik deck: pisanie w polu zdejmuje komunikat bledu', await dict_err(pg) is None)
    await pg.fill('#dict-add-orig', ''); await pg.fill('#dict-add-to', '')
    # an error from the core (set_config rejects) shown in the same row, the list rolls back
    await pg.evaluate("window.__sc = Bridge.setConfig; Bridge.setConfig = () => Promise.resolve({ ok: false, errors: [{ field: 'vocabulary', message: 'słownik: max 2000 terminów (rdzeń)' }], message: 'x' }); 0")
    await pg.fill('#dict-add-orig', 'Rdzen'); await pg.click('#dict-add-btn'); await pg.wait_for_timeout(150)
    err = await dict_err(pg); v = await dcfg(pg, 'vocabulary')
    await pg.evaluate("Bridge.setConfig = window.__sc; 0")
    check('slownik deck: blad z rdzenia (set_config) trafia do wiersza dodawania, pozycja nie zostaje na liscie', err == 'słownik: max 2000 terminów (rdzeń)' and v == v0 and await pg.evaluate("document.querySelectorAll('.dict-row[data-kind=term]').length") == len(v0), (err, v))
    await pg.fill('#dict-add-orig', '')
    # (8) filler words
    await pg.locator('#dict-fill-word').focus(); await pg.wait_for_timeout(150)
    r = await pg.evaluate("""() => ({ title: document.querySelector('.dict-sub').textContent, chips: [...document.querySelectorAll('.dict-chip')].map(x => x.textContent.trim()), aria: document.querySelector('.dict-chip').getAttribute('aria-label') })""")
    check('slownik deck: sekcja "Slowa wypelniajace" pod lista (chipy z ✕, dodawanie)', r['title'] == 'Słowa wypełniające' and r['chips'] == ['yyy', 'eee', 'no więc', 'znaczy'] and r['aria'] == 'Usuń słowo wypełniające: yyy', r)
    await pg.fill('#dict-fill-word', 'ehm'); await dclick(pg, '#dict-fill-btn'); await pg.wait_for_timeout(200)
    fw = await dcfg(pg, 'filler_words')
    async def fbad(w, expect):
        await pg.fill('#dict-fill-word', w); await dclick(pg, '#dict-fill-btn'); await pg.wait_for_timeout(100)
        err = await dict_err(pg, '.dict-fill-add'); return err is not None and expect in err and await pg.evaluate("document.getElementById('dict-fill-word').getAttribute('aria-invalid')") == 'true', err
    fr = [await fbad('', 'puste'), await fbad('x' * 101, 'max 100 znaków'), await fbad('YYY', 'już jest')]
    await pg.fill('#dict-fill-word', ''); await pg.screenshot(path=DSHOTS + '/deck-wypelniacze.png')
    await dclick(pg, '#dict-fw-0'); await pg.wait_for_timeout(200)
    fw2 = await dcfg(pg, 'filler_words')
    check('slownik deck: wypelniacze - dodanie do filler_words, bledy przy polu (puste, 101 znakow, duplikat), usuniecie chipem',
          fw[-1] == 'ehm' and len(fw) == 5 and all(x[0] for x in fr) and fw2 == fw[1:], (fw, fr, fw2))
    check('slownik deck: wypelniacze nie zmieniaja zamian ani terminow', await dcfg(pg, 'replacements') == r0 and await dcfg(pg, 'vocabulary') == v0)
    # (9) the gate (featureGate): the switch, description, settings preserved
    await pg.locator('#gate-dict').focus(); await pg.wait_for_timeout(150)
    await dclick(pg, '#gate-dict'); await pg.wait_for_timeout(250)
    r = await pg.evaluate("""() => ({ checked: document.getElementById('gate-dict').getAttribute('aria-checked'), flag: localStorage.getItem('diktilo.feature.dictionary'), body: document.querySelector('#gate-dict').closest('.feature-gate').querySelector('.feature-body').hidden,
      note: document.querySelector('.feature-note:not([hidden])') && document.querySelector('.feature-note:not([hidden])').textContent, summary: document.querySelector('#gate-dict').closest('.feature-gate').querySelector('.feature-summary').textContent, role: document.getElementById('gate-dict').getAttribute('role') })""")
    await deck_fit(pg, 'slownik-wylaczony', problems)
    check('slownik deck: bramka UI.featureGate (przelacznik, opis "co to jest"); wylaczenie chowa ekran, flaga w localStorage, notka uczciwie mowi, ze zapisane zamiany i terminy nadal dzialaja, dane w configu zostaja',
          r['role'] == 'switch' and r['checked'] == 'false' and r['flag'] == '0' and r['body'] and 'nadal działają' in r['note'] and 'Zamiany' in r['summary'] and len(await dcfg(pg, 'replacements')) == 2, r)
    await pg.screenshot(path=DSHOTS + '/deck-wylaczony.png')
    await dclick(pg, '#gate-dict'); await pg.wait_for_selector('.dict-add'); await pg.wait_for_timeout(200)
    check('slownik deck: ponowne wlaczenie przywraca liste', await pg.evaluate("document.querySelectorAll('.dict-row').length") == 6 and await pg.evaluate("localStorage.getItem('diktilo.feature.dictionary')") == '1')
    # (10) on-screen keyboard: the add field lands at the top
    await pg.locator('#dict-add-orig').focus(); await pg.wait_for_timeout(150)
    await pg.focus('#dict-add-orig'); await pg.evaluate("PadNav.dispatch('activate', 'test')"); await pg.wait_for_timeout(300)
    r = await pg.evaluate("""() => { const f = document.getElementById('dict-add-orig').getBoundingClientRect(), k = document.querySelector('.kbd-dock').getBoundingClientRect(), d = document.querySelector('.dict'),
      head = document.querySelector('.feature-gate.dict-typing > .feature-head'); return { open: Keyboard.isOpen(), el: Keyboard.element().id, typing: d.dataset.typing, fieldBottom: Math.round(f.bottom), kbdTop: Math.round(k.top), headHidden: !!head && getComputedStyle(head).display === 'none',
        tools: getComputedStyle(document.querySelector('.dict-tools')).display, rowsHidden: [...document.querySelectorAll('.dict-list > li:not(.dict-add)')].every(x => getComputedStyle(x).display === 'none'), fill: getComputedStyle(document.querySelector('.dict-sec-fill')).display }; }""")
    await pg.evaluate("Keyboard.handle('activate')"); await pg.wait_for_timeout(100)
    typed = await pg.evaluate("document.getElementById('dict-add-orig').value.length")
    await deck_fit(pg, 'slownik-klawiatura-pole', problems)
    await pg.screenshot(path=DSHOTS + '/deck-klawiatura-pole.png')
    await pg.evaluate("PadNav.dispatch('back', 'test')"); await pg.wait_for_timeout(300)
    r2 = await pg.evaluate("[document.querySelector('.dict').dataset.typing === undefined, document.querySelectorAll('.dict-row').length, !!document.querySelector('.feature-gate .feature-head') && getComputedStyle(document.querySelector('.feature-gate .feature-head')).display !== 'none']")
    check('slownik deck: klawiatura ekranowa na polu dodawania - wiersz pol jest u gory ponad klawiatura (a nie pod nia), reszta ekranu chowa sie na czas pisania i wraca po "Gotowe"; znak z klawiatury trafia do pola',
          r['open'] and r['el'] == 'dict-add-orig' and r['typing'] == 'add' and r['fieldBottom'] < r['kbdTop'] - 100 and r['fieldBottom'] < 260 and r['headHidden'] and r['tools'] == 'none' and r['rowsHidden'] and r['fill'] == 'none'
          and typed == 1 and r2 == [True, 6, True], (r, typed, r2))
    await pg.fill('#dict-add-orig', '')
    await pg.evaluate("document.getElementById('dict-repl-0').click()"); await pg.wait_for_timeout(200)
    await pg.evaluate("document.querySelector('.dict-edit input').focus(); PadNav.dispatch('activate', 'test')"); await pg.wait_for_timeout(250)
    r = await pg.evaluate("""() => ({ typing: document.querySelector('.dict').dataset.typing, top: Math.round(document.querySelector('.dict-edit').getBoundingClientRect().bottom), kbd: Math.round(document.querySelector('.kbd-dock').getBoundingClientRect().top) })""")
    await pg.screenshot(path=DSHOTS + '/deck-edycja-klawiatura.png')
    await deck_fit(pg, 'slownik-klawiatura-edycja', problems)
    await pg.evaluate("PadNav.dispatch('back', 'test')"); await pg.wait_for_timeout(250)
    await pg.click('.dict-edit .btn >> text=Anuluj'); await pg.wait_for_timeout(150)
    check('slownik deck: klawiatura ekranowa na polu edytowanego wiersza - wiersz edycji przewiniety u gory, nad klawiatura', r['typing'] == 'row' and r['top'] < r['kbd'] - 100, r)
    await pg.focus('#dict-search'); await pg.evaluate("PadNav.dispatch('activate', 'test')"); await pg.wait_for_timeout(250)
    r = await pg.evaluate("""() => ({ typing: document.querySelector('.dict').dataset.typing, list: document.querySelectorAll('.dict-row').length, add: getComputedStyle(document.querySelector('.dict-add')).display })""")
    await pg.evaluate("PadNav.dispatch('back', 'test')"); await pg.wait_for_timeout(200)
    check('slownik deck: klawiatura na polu szukania - pole i wyniki widoczne nad klawiatura (wiersz dodawania schowany)', r['typing'] == 'search' and r['list'] == 6 and r['add'] == 'none', r)
    # (11) gamepad reachability
    await pg.evaluate("document.querySelector('.deck-tab[aria-selected=true]').focus()")
    rb = await pg.evaluate(PAD_BFS, 4000)
    check('slownik deck: kazda kontrolka (pola, Dodaj, wiersze, ✕, chipy, szukanie) osiagalna strzalkami', 'error' not in rb and not rb['missing'] and rb['targets'] >= 14, rb)
    check('slownik deck: brak bledow JS', not pg.errs, pg.errs); await ctx.close()

    # many entries: pages, focus on the last row switches the page; entry-count limits
    ctx, pg = await deck_page(b, 'modes'); await pg.wait_for_selector('.mode-tile')
    await pg.evaluate("Bridge.setConfig({ vocabulary: Array.from({ length: 40 }, (_, i) => 'Termin ' + i) }).then(() => App.show('modes', false))"); await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(300)
    await dict_open(pg)
    n = await deck_pages(pg, 'slownik-wiele', problems, '.deck-tabpanel:not([hidden])')
    await pg.evaluate("document.getElementById('dict-fill-word').focus()"); await pg.wait_for_timeout(200)
    r = await pg.evaluate("[document.querySelector('.deck-tabpanel:not([hidden]) .deck-paged').dataset.page, document.querySelector('.deck-tabpanel:not([hidden]) .deck-paged').dataset.pages]")
    check('slownik deck: 45 pozycji = wiele stron (>= 3), kazda miesci sie w 1280x800 bez uciecia wiersza; fokus na polu wypelniaczy (koniec) przelacza na ostatnia strone', n >= 3 and r[0] == r[1] == str(n), (n, r))
    await pg.evaluate("Bridge.setConfig({ vocabulary: Array.from({ length: 2000 }, (_, i) => 't' + i), replacements: Array.from({ length: 1000 }, (_, i) => ['o' + i, 'z' + i]) }).then(() => App.show('modes', false))")
    await pg.wait_for_selector('.mode-tile', state='attached'); await pg.wait_for_timeout(500); await dict_open(pg)
    await pg.fill('#dict-add-orig', 'nowy termin'); await pg.click('#dict-add-btn'); await pg.wait_for_timeout(150); e1 = await dict_err(pg)
    await pg.fill('#dict-add-orig', 'nowy'); await pg.fill('#dict-add-to', 'NOWY'); await pg.click('#dict-add-btn'); await pg.wait_for_timeout(150); e2 = await dict_err(pg)
    await pg.fill('#dict-add-orig', ''); await pg.fill('#dict-add-to', '')
    await pg.locator('#dict-fill-word').focus(); await pg.wait_for_timeout(150)
    await pg.evaluate("Bridge.setConfig({ filler_words: Array.from({ length: 1000 }, (_, i) => 'w' + i) }).then(() => App.show('modes', false))"); await pg.wait_for_selector('.mode-tile', state='attached'); await pg.wait_for_timeout(400); await dict_open(pg)
    await pg.fill('#dict-fill-word', 'jeszcze'); await dclick(pg, '#dict-fill-btn'); await pg.wait_for_timeout(150); e3 = await dict_err(pg, '.dict-fill-add')
    check('slownik deck: limity liczby pozycji przy polu (2000 terminow, 1000 zamian, 1000 wypelniaczy)', e1 and 'max 2000 terminów' in e1 and e2 and 'max 1000 pozycji' in e2 and e3 and 'max 1000 słów' in e3, (e1, e2, e3))
    check('slownik deck: wiele pozycji - brak bledow JS', not pg.errs, pg.errs); await ctx.close()

    # warning bar: only when no mode has an LLM; "Otworz Tryby" (Open Modes) goes to the Modes tab
    ctx, pg = await deck_page(b, 'modes'); await pg.wait_for_selector('.mode-tile')
    await pg.evaluate("""Bridge.listModes().then(async f => { for (const m of f.modes) await Bridge.updateMode(Object.assign({}, m, { enhance: false })); App.show('modes', false); })""")
    await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(300); await dict_open(pg)
    r = await pg.evaluate("""() => { const w = document.querySelector('.dict-warn'); return { n: document.querySelectorAll('.dict-warn').length, text: w && w.textContent, btn: w && w.querySelector('button').textContent.trim(), role: w && w.getAttribute('role'),
      before: w && w.nextElementSibling.className }; }""")
    await pg.screenshot(path=DSHOTS + '/deck-ostrzezenie.png')
    await deck_pages(pg, 'slownik-ostrzezenie', problems, '.deck-tabpanel:not([hidden])')
    await dclick(pg, '#dict-open-modes'); await pg.wait_for_timeout(300)
    r2 = await pg.evaluate("[document.querySelector('.deck-tab[aria-selected=true]').textContent, document.activeElement.textContent, document.querySelectorAll('.mode-tile').length, [...document.querySelectorAll('.deck-tabpanel')].map(x => x.hidden)]")
    check('slownik deck: pasek ostrzezenia TYLKO gdy zaden tryb nie ma LLM ("termin pomaga ... tylko przy wlaczonym LLM") z przyciskiem "Otworz Tryby", ktory przechodzi do zakladki Tryby (fokus na zakladce)',
          r['n'] == 1 and 'Żaden tryb nie ma włączonego LLM' in r['text'] and 'tylko przy włączonym LLM' in r['text'] and r['btn'] == 'Otwórz Tryby' and r2[0] == 'Tryby' and r2[1] == 'Tryby' and r2[2] == 6 and r2[3] == [False, True, True], (r, r2))
    await pg.evaluate("Bridge.listModes().then(f => Bridge.updateMode(Object.assign({}, f.modes[0], { enhance: true }))).then(() => App.show('modes', false))")
    await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(300); await dict_open(pg)
    check('slownik deck: wlaczenie LLM w jednym trybie zdejmuje pasek ostrzezenia', await pg.evaluate("document.querySelectorAll('.dict-warn').length") == 0)
    check('slownik deck (ostrzezenie): brak bledow JS', not pg.errs, pg.errs); await ctx.close()

    # empty vocabulary: empty state, default fillers; disabled on a fresh profile (without replacements and terms)
    ctx, pg = await deck_page(b, 'modes', init="try{localStorage.setItem('diktilo.feature.dictionary','1')}catch(e){}")
    await pg.wait_for_selector('.mode-tile')
    await pg.evaluate("Bridge.setConfig({ replacements: [], vocabulary: [], filler_words: [] }).then(() => App.show('modes', false))"); await pg.wait_for_selector('.mode-tile'); await pg.wait_for_timeout(300); await dict_open(pg)
    r = await pg.evaluate("""() => ({ empty: document.querySelector('.dict-list .empty').textContent, rows: document.querySelectorAll('.dict-row').length, fill: document.querySelector('.dict-chips .empty').textContent, add: !!document.querySelector('.dict-add'), count: document.querySelector('.dict-count').textContent })""")
    await pg.screenshot(path=DSHOTS + '/deck-pusty.png')
    await deck_pages(pg, 'slownik-pusty', problems, '.deck-tabpanel:not([hidden])')
    check('slownik deck: pusty stan - komunikat z zacheta, wiersz dodawania na miejscu, pusta lista wypelniaczy', r['empty'].startswith('Słownik jest pusty') and r['rows'] == 0 and r['fill'] == 'Brak słów wypełniających.' and r['add'] and r['count'] == 'Razem: 0', r)
    check('slownik deck (pusty): brak bledow JS', not pg.errs, pg.errs); await ctx.close()

async def desktop_dict_tests(b):
    ctx, pg = await deck_page(b, 'modes', query=''); await pg.wait_for_selector('article.mode-card'); await pg.wait_for_selector('.dict-add'); await pg.wait_for_timeout(200)
    r = await pg.evaluate("""() => ({ tabs: document.querySelectorAll('.deck-tab').length, gate: document.getElementById('gate-dict').closest('.feature-gate') !== null, info: !!document.querySelector('.feature-gate:has(#gate-dict) .feature-info'),
      summary: document.querySelector('.feature-gate:has(#gate-dict) .feature-summary').textContent, rows: document.querySelectorAll('.dict-row').length, kinds: [...document.querySelectorAll('.dict-kind')].map(x => x.textContent).join(','),
      title: document.querySelector('#gate-dict').closest('.feature-gate').querySelector('.feature-title').textContent, hscroll: document.documentElement.scrollWidth <= innerWidth })""")
    await pg.locator('.dict-add').scroll_into_view_if_needed(); await pg.screenshot(path=DSHOTS + '/desktop-lista.png', full_page=True)
    check('slownik desktop: sekcja pod celami zapisu za bramka (przelacznik, opis i podpowiedz), jedna lista z odznakami, bez zakladek', r['tabs'] == 0 and r['gate'] and r['info'] and r['title'] == 'Słownik i zamiany' and r['rows'] == 5 and r['kinds'] == 'zamiana,zamiana,termin,termin,termin' and r['hscroll'], r)
    await pg.fill('#dict-add-orig', 'obsidian'); await pg.fill('#dict-add-to', 'Obsidian'); await pg.press('#dict-add-to', 'Enter'); await pg.wait_for_timeout(250)
    rp = await dcfg(pg, 'replacements')
    check('slownik desktop: Enter w polu dodaje zamiane (zapis w configu)', rp[-1] == ['obsidian', 'Obsidian'], rp)
    await pg.click('#dict-repl-0'); await pg.fill('.dict-edit input >> nth=0', 'kopiuj,kopi uj'); await pg.press('.dict-edit input >> nth=0', 'Enter'); await pg.wait_for_timeout(250)
    rp = await dcfg(pg, 'replacements')
    check('slownik desktop: edycja w miejscu (Enter zapisuje)', rp[0] == ['kopiuj,kopi uj', 'Kopiuj'], rp)
    await pg.click('#dict-repl-0'); await pg.press('.dict-edit input >> nth=0', 'Escape'); await pg.wait_for_timeout(150)
    check('slownik desktop: Esc w edycji anuluje', await pg.evaluate("document.querySelectorAll('.dict-edit').length") == 0 and (await dcfg(pg, 'replacements'))[0][0] == 'kopiuj,kopi uj')
    await pg.fill('#dict-search', 'OBSIDIAN'); await pg.wait_for_timeout(300)
    check('slownik desktop: szukanie', await pg.evaluate("document.querySelectorAll('.dict-row').length") == 1)
    await pg.fill('#dict-search', ''); await pg.wait_for_timeout(250)
    await pg.click('#dict-x-0'); await pg.wait_for_timeout(200)
    check('slownik desktop: usuwanie terminu', len(await dcfg(pg, 'vocabulary')) == 2)
    await pg.fill('#dict-fill-word', 'hmm'); await pg.press('#dict-fill-word', 'Enter'); await pg.wait_for_timeout(200)
    check('slownik desktop: slowa wypelniajace (Enter dodaje)', (await dcfg(pg, 'filler_words'))[-1] == 'hmm')
    await pg.fill('#dict-add-orig', 'z' * 81); await pg.click('#dict-add-btn'); await pg.wait_for_timeout(120)
    check('slownik desktop: blad walidacji przy polu', 'max 80 znaków' in (await dict_err(pg) or ''))
    await pg.set_viewport_size({'width': 820, 'height': 700}); await pg.wait_for_timeout(250)
    check('slownik desktop: waskie okno 820 bez poziomego scrolla', await pg.evaluate("document.documentElement.scrollWidth <= window.innerWidth"))
    check('slownik desktop: brak bledow JS', not pg.errs, pg.errs); await ctx.close()

async def dict_logic_tests(b):
    pg = await fresh(b)
    r = await pg.evaluate("""() => { const V = Validate, base = {speaches_url:'http://x:1', model:'m', llm_endpoint:'', hotkey:'F9', hotkey_mode:'toggle', hotkey_backend:'auto',
        hotkey_max_recording_secs:120, hotkey_debounce_ms:30, paste_mode:'type', paste_shortcut:'ctrl_v', language:null, audio_device:null};
      const f = (o) => V.validateConfig(Object.assign({}, base, o)).map(e => e.field), msg = V.validateConfig(Object.assign({}, base, { vocabulary: ['a'.repeat(81)] }))[0];
      const T = (t, l, s) => (V.termError(t, l, s) || {}).message || null, R = (o, t, l, s) => (V.replacementError(o, t, l, s) || {}).message || null, W = (w, l, s) => (V.fillerError(w, l, s) || {}).message || null;
      return { ok: f({ vocabulary: ['Herdr', 'KOReader'] }), many: f({ vocabulary: Array(2001).fill('a') }), max: f({ vocabulary: Array(2000).fill('a') }), empty: f({ vocabulary: [' '] }), ctl: f({ vocabulary: ['a\\u0007b'] }), long: f({ vocabulary: ['a'.repeat(81)] }),
        long80: f({ vocabulary: ['a'.repeat(80)] }), uni80: f({ vocabulary: ['ą'.repeat(80)] }), msg: msg && msg.message, lim: V.LIMITS,
        t1: T('Herdr', ['herdr']), t2: T('Herdr', ['Herdr'], 0), t3: T(' ', []), t4: T('Żółć', ['zolc']), t5: T('x'.repeat(2000), []), t6: T('ok', Array(2000).fill('a')), t7: T('ok', Array(2000).fill('a'), 5),
        r1: R('', 'x', []), r2: R('a', '', []), r3: R('a'.repeat(501), 'x', []), r4: R('a', 'x'.repeat(2001), []), r5: R('ABC', 'x', [['abc', 'y']]), r6: R('abc', 'x', [['abc', 'y']], 0), r7: R('a', 'b', Array(1000).fill(['q', 'w'])), r8: R('c', 'z', [['a','b'],['c','d']], 1),
        w1: W('', []), w2: W('x'.repeat(101), []), w3: W('Yyy', ['yyy']), w4: W('a', Array(1000).fill('b')), w5: W('a\\u0001', []) }; }""")
    check('slownik: Validate.validateConfig sprawdza vocabulary jak Config::validate (2000 / niepusty / bez sterujacych / 80 znakow liczonych w znakach)',
          r['ok'] == [] and r['many'] == ['vocabulary'] and r['max'] == [] and r['empty'] == ['vocabulary'] and r['ctl'] == ['vocabulary'] and r['long'] == ['vocabulary'] and r['long80'] == [] and r['uni80'] == [], r)
    check('slownik: walidatory pozycji (termin, zamiana, wypelniacz): puste, limity znakow i liczby, sterujace, duplikaty bez wielkosci liter i diakrytykow, wylaczenie edytowanej pozycji (skip)',
          r['t1'] and 'już jest' in r['t1'] and r['t2'] is None and 'pusty' in r['t3'] and r['t4'] and 'już jest' in r['t4'] and 'max 80' in r['t5'] and 'max 2000' in r['t6'] and r['t7'] is None
          and 'oryginał nie może być pusty' in r['r1'] and 'zamiennik nie może być pusty' in r['r2'] and 'max 500' in r['r3'] and 'max 2000' in r['r4'] and 'już istnieje' in r['r5'] and r['r6'] is None and 'max 1000' in r['r7'] and r['r8'] is None
          and 'puste' in r['w1'] and 'max 100' in r['w2'] and 'już jest' in r['w3'] and 'max 1000' in r['w4'] and 'sterujących' in r['w5'], r)
    rust = open(os.path.join(ROOT, '..', 'crates', 'diktilo-core', 'src', 'config.rs'), encoding='utf-8').read() + open(os.path.join(ROOT, '..', 'crates', 'diktilo-core', 'src', 'vocabulary.rs'), encoding='utf-8').read()
    def num(n): m = re.search(r'pub const ' + n + r': usize = (\d+);', rust); return int(m.group(1)) if m else None
    lim = {'replacements': num('MAX_REPLACEMENTS'), 'replOrig': num('MAX_REPLACEMENT_ORIGINAL_CHARS'), 'replTo': num('MAX_REPLACEMENT_CHARS'), 'filler': num('MAX_FILLER_WORDS'),
           'fillerWord': num('MAX_FILLER_WORD_CHARS'), 'vocabulary': num('MAX_VOCABULARY'), 'term': num('MAX_VOCABULARY_TERM_CHARS')}
    tmpl = 'słownik: max {} terminów, każdy niepusty, bez znaków sterujących, max {} znaków'
    check('slownik: limity i komunikat vocabulary w Validate zgodne z config.rs / vocabulary.rs', r['lim'] == lim and tmpl in rust and r['msg'] == tmpl.format(lim['vocabulary'], lim['term']), (r['lim'], lim, r['msg']))
    r = await pg.evaluate("""async () => { const before = (await Bridge.getConfig()).vocabulary.length; const bad = await Bridge.setConfig({ vocabulary: ['ok', ' '] }); const after = (await Bridge.getConfig()).vocabulary.length;
      const good = await Bridge.setConfig({ vocabulary: ['A', 'B'] }); const c = await Bridge.getConfig(); return { bad: [bad.ok, bad.errors.map(e => e.field)], same: before === after, good: good.ok, voc: c.vocabulary, key: c.llm_api_key, rep: c.replacements.length }; }""")
    check('slownik: mock set_config odrzuca zly vocabulary (jak rdzen) i przyjmuje poprawny, klucz API zostaje "***"', r['bad'] == [False, ['vocabulary']] and r['same'] and r['good'] and r['voc'] == ['A', 'B'] and r['key'] == '***' and r['rep'] == 2, r)
    r = await pg.evaluate("""() => { const F = Features; F.reset(); const o = {};
      o.empty = F.runConfigMigrationOnce({ replacements: [], vocabulary: [], filler_words: ['yyy'] }); o.emptyFlag = F.isEnabled('dictionary'); o.marker = localStorage.getItem('diktilo.features.migrated.cfg.v1');
      o.again = F.runConfigMigrationOnce({ vocabulary: ['x'] }); o.againFlag = F.isEnabled('dictionary');
      F.reset(); o.rep = F.runConfigMigrationOnce({ replacements: [['a', 'b']] }); o.repFlag = F.isEnabled('dictionary');
      F.reset(); o.voc = F.runConfigMigrationOnce({ vocabulary: ['x'] }); o.vocFlag = F.isEnabled('dictionary');
      F.reset(); F.setEnabled('dictionary', false); o.expl = F.runConfigMigrationOnce({ vocabulary: ['x'] }); o.explFlag = F.isEnabled('dictionary');
      F.reset(); o.modesMig = F.runMigrationOnce({ default_mode: 'a', modes: [{ id: 'a', output: 'paste', enhance: true }], targets: [] }); o.dictAfterModes = F.isEnabled('dictionary'); F.reset(); return o; }""")
    check('slownik: Features.dictionary - domyslnie wylaczone; migracja raz wlacza przy niepustych zamianach/terminach (wypelniacze sie nie licza), nie nadpisuje jawnego wyboru, nie miesza sie z migracja trybow',
          r['empty'] == [] and r['emptyFlag'] is False and r['marker'] == '1' and r['again'] == [] and r['againFlag'] is False and r['rep'] == ['dictionary'] and r['repFlag'] and r['voc'] == ['dictionary'] and r['vocFlag']
          and r['expl'] == [] and r['explFlag'] is False and r['modesMig'] == [] and r['dictAfterModes'] is False, r)
    await pg.context.close()

async def dict_tests(b):
    await dict_logic_tests(b)
    problems = []
    await deck_dict_tests(b, problems)
    check('slownik deck: kazda strona kazdego stanu miesci sie w 1280x800 (bez przewijania i uciętych elementow)', not problems, problems)
    await desktop_dict_tests(b)

# ---------- the Tikety (Tickets) app (TASK-86): tikety.html on the mock ----------
TK_STATE = """() => { const S = Tikety.state(), q = (s) => [...document.querySelectorAll(s)];
  const vis = (el) => el && el.getClientRects().length > 0;
  return { screen: S.screen, i: S.i, e: S.e, n: S.items.length, ids: S.items.map(x => x.id), src: document.getElementById('tk-src').textContent,
    msg: document.getElementById('tk-msg').textContent, msgKind: document.getElementById('tk').dataset.msg,
    rows: q('.tk-row').length, cur: (document.querySelector('.tk-row[aria-current="true"] .tk-badge') || {}).textContent,
    entries: q('.tk-entry').map(x => ({ cur: x.getAttribute('aria-current') === 'true', checked: x.getAttribute('aria-checked'), text: x.textContent })),
    hint: document.getElementById('tk-hint').textContent, kbd: !!document.querySelector('.kbd-dock'), preview: !document.getElementById('tk-preview').hidden,
    bye: !document.getElementById('tk-bye').hidden, exited: window.MockBackend.exited || 0, pulses: window.MockBackend.pulses || 0,
    reqs: window.__tkRequests, title: document.getElementById('tk-e-title').value, desc: document.getElementById('tk-e-desc').value,
    shotImg: vis(document.getElementById('tk-shot-img')), confirm: !document.getElementById('tk-confirm').hidden, hold: !document.getElementById('tk-hold').hidden,
    holdScale: document.getElementById('tk-hold-bar').style.transform, dismissed: window.__tkDismissed || [] }; }"""
TK_FIT = """() => { const bad = [], chk = (el, n) => { if (el.scrollHeight > el.clientHeight + 1 || el.scrollWidth > el.clientWidth + 1) bad.push(n + ' ' + el.scrollHeight + '>' + el.clientHeight + ' ' + el.scrollWidth + '>' + el.clientWidth); };
  chk(document.documentElement, 'html'); chk(document.body, 'body');
  ['tk-list', 'tk-entries', 'tk-hint'].forEach((id) => { const el = document.getElementById(id); if (el.getClientRects().length) chk(el, id); });
  document.querySelectorAll('#tk button, #tk input, #tk textarea, .tk-row, .tk-entry').forEach((el) => { if (!el.getClientRects().length) return; const r = el.getBoundingClientRect();
    if (r.right > innerWidth + 1 || r.bottom > innerHeight + 1 || r.left < -1 || r.top < -1) bad.push('poza oknem ' + (el.id || el.className)); });
  const px = [...document.querySelectorAll('#tk *')].filter(e => e.getClientRects().length && e.childNodes.length && [...e.childNodes].some(n => n.nodeType === 3 && n.textContent.trim()))
    .map(e => parseFloat(getComputedStyle(e).fontSize)).filter(x => x < 16);
  if (px.length) bad.push('czcionka < 16 px: ' + px.length);
  return bad; }"""

async def tk_page(b, query='?ui=deck'):
    ctx = await b.new_context(viewport={'width': 1280, 'height': 800})
    await ctx.add_init_script(FAKE_PAD)
    await ctx.add_init_script("window.DIKTILO_TK_POLL_MS = 60; window.DIKTILO_TK_HOLD_MS = 700;")
    pg = await ctx.new_page(); pg.errs = []
    pg.on('pageerror', lambda e: pg.errs.append('PAGEERR ' + str(e)))
    await pg.goto(U + 'tikety.html' + query)
    await pg.wait_for_selector('#tk[data-state="ready"]'); await pg.wait_for_timeout(150)
    return ctx, pg

async def tk_key(pg, key, ms=120):
    await pg.keyboard.press(key); await pg.wait_for_timeout(ms)

async def tk_hold(pg, key='Escape', ms=900):
    """B przytrzymane: keydown, ms, keyup (Escape z ukladu Steam Input)."""
    await pg.keyboard.down(key); await pg.wait_for_timeout(ms); await pg.keyboard.up(key); await pg.wait_for_timeout(120)

SCIAG_STATE = """() => { const box = document.querySelector('.sciag'), tab = document.querySelector('.sciag-tab[aria-selected=true]');
  return { open: Sciagawka.isOpen(), tab: tab && tab.textContent, tabs: [...document.querySelectorAll('.sciag-tab')].map((x) => x.id.replace('sciag-tab-', '')),
    rows: [...document.querySelectorAll('.sciag-r')].map((r) => r.querySelector('.sciag-o').textContent + '=' + r.querySelector('.sciag-k').textContent),
    focusIn: !!box && box.contains(document.activeElement), act: document.activeElement && (document.activeElement.id || document.activeElement.className) }; }"""
SCIAG_FIT = """() => { const out = []; const box = document.querySelector('.sciag'), b = box.getBoundingClientRect();
  if (b.top < 0 || b.left < 0 || b.bottom > innerHeight || b.right > innerWidth) out.push('karta poza oknem ' + JSON.stringify([b.top, b.bottom]));
  if (box.scrollHeight > box.clientHeight + 1) out.push('karta przewija sie ' + box.scrollHeight + '>' + box.clientHeight);
  document.querySelectorAll('.sciag-r').forEach((r) => { const o = r.querySelector('.sciag-o'), k = r.querySelector('.sciag-k');
    if (o.getBoundingClientRect().right > k.getBoundingClientRect().left + 1) out.push('opis wchodzi na przyciski: ' + o.textContent); });
  return out; }"""

async def sciag_tests(b):
    """Sciagawka skrotow okna (wybor usera, seria elektilo „diktilo-sciagawka-ux”, 2026-11-24): zamiast legendy na dole okna."""
    ctx, pg = await deck_page(b, 'history', init=FAKE_PAD); await pg.wait_for_selector('.hrow')
    await pg.evaluate("window.dispatchEvent(new Event('gamepadconnected'))"); await pg.wait_for_timeout(200)
    h = await pg.evaluate("""() => { const e = document.querySelector('.sciag-hint'), r = e.getBoundingClientRect(), c = document.querySelector('.content').getBoundingClientRect();
      return { text: e.textContent, legend: !!document.querySelector('.pad-legend, .pad-state'), inside: r.right <= innerWidth && r.bottom <= innerHeight, corner: r.left > innerWidth / 2 && r.top > innerHeight - 60,
        under: [...document.querySelectorAll('#main button, #main .hrow')].every((x) => { const q = x.getBoundingClientRect(); return !q.height || q.bottom <= r.top + 1 || q.right <= r.left || q.left >= r.right; }) }; }""")
    check('sciagawka deck: bez legendy i stanu pada; w prawym dolnym rogu tylko „≡ przytrzymane: skróty”, nie zaslania kontrolek',
          h['text'] == '≡ przytrzymane: skróty' and not h['legend'] and h['inside'] and h['corner'] and h['under'], h)
    f0 = await act(pg)
    # ≡ short = nothing; View + ≡ (the service's dictation chord) = nothing; ≡ held 400+ ms = cheat sheet
    await pad_press(pg, 9, 150); r1 = await pg.evaluate("Sciagawka.isOpen()")
    await pg.evaluate("window.__pad.buttons[9] = window.__pad.buttons[8] = { pressed: true, touched: true, value: 1 }"); await pg.wait_for_timeout(650)
    await pg.evaluate("window.__pad.buttons[9] = window.__pad.buttons[8] = { pressed: false, touched: false, value: 0 }"); await pg.wait_for_timeout(100)
    r2 = await pg.evaluate("Sciagawka.isOpen()")
    await pad_hold(pg, 9, 650); s = await pg.evaluate(SCIAG_STATE)
    check('sciagawka deck: ≡ krotko i View + ≡ nic nie otwieraja; ≡ przytrzymane otwiera na zakladce biezacego ekranu („tu jestes”), fokus w karcie',
          r1 is False and r2 is False and s['open'] and s['tab'] == 'Historia · tu jesteś' and s['focusIn'] and s['tabs'] == ['start', 'history', 'modes', 'settings', 'keyboard', 'all'], (r1, r2, s))
    check('sciagawka deck: wiersze Historii z przyciskami pada (opis z lewej, przycisk z prawej)', 'Otwórz wpis=A' in s['rows'] and 'Strona wpisów=L2 R2' in s['rows'] and not any('Delete' in r or 'Home' in r for r in s['rows']), s['rows'])
    problems = []
    for i in range(6):
        bad = await pg.evaluate(SCIAG_FIT)
        if bad: problems.append(f'zakladka {i}: ' + '; '.join(bad))
        if SHOTS: await pg.screenshot(path=os.path.join(SHOTS, f'sciagawka-{i}.png'))
        await pad_press(pg, 5)
    check('sciagawka deck: kazda zakladka miesci sie w 1280x800 bez przewijania; R1 przechodzi cyklicznie przez 6 zakladek', not problems, problems)
    s = await pg.evaluate(SCIAG_STATE)
    await pad_press(pg, 4); s2 = await pg.evaluate(SCIAG_STATE)
    w = await pg.evaluate("[...document.querySelectorAll('.sciag-r .sciag-o')].map((x) => x.textContent)")
    check('sciagawka deck: L1 wstecz (Historia -> Start), Wszedzie ma fidbek L4 + R4 i sama sciagawke', s['tab'] == 'Historia · tu jesteś' and s2['tab'] == 'Start', (s['tab'], s2['tab']))
    await pg.evaluate("document.getElementById('sciag-tab-all').click()"); s3 = await pg.evaluate(SCIAG_STATE)
    check('sciagawka deck: Wszedzie: ✛, A, B, L1 R1, L2 R2, ≡ przytrzymane, L4 + R4', all(x in s3['rows'] for x in ['Wstecz=B', 'Poprzedni / następny ekran=L1 R1', 'Ta ściągawka=≡ przytrzymane', 'Uwaga głosowa (zrzut i nagranie)=L4 + R4 przytrzymane']), s3['rows'])
    # gamepad actions do not leak underneath; B closes and returns focus
    await pad_press(pg, 7); await pad_press(pg, 0); await pad_press(pg, 1); await pg.wait_for_timeout(100)
    s4 = await pg.evaluate(SCIAG_STATE); f1 = await act(pg)
    check('sciagawka deck: R2/A przy otwartej nic nie robia pod spodem; B zamyka i oddaje fokus', not s4['open'] and f1 == f0 and await pg.evaluate("location.hash") == '#history', (s4, f0, f1))
    await pad_hold(pg, 9, 650); await pad_hold(pg, 9, 650)
    check('sciagawka deck: drugie przytrzymanie ≡ zamyka', not await pg.evaluate("Sciagawka.isOpen()"))
    # on-screen keyboard: gamepad buttons on the keys, the cheat sheet opens on "Klawiatura" (Keyboard), B closes only the cheat sheet
    await pg.evaluate("document.getElementById('hist-search').focus()"); await pad_press(pg, 0)
    kb = await pg.evaluate("[Keyboard.isOpen(), !!document.querySelector('.kbd-hints'), [...document.querySelectorAll('.kbd-key .kbd-pad')].map((e) => e.textContent).join(' '), [...document.querySelectorAll('.kbd-key')].map((k) => k.getAttribute('aria-label')).filter((x) => /Kursor/.test(x || ''))]")
    await pad_hold(pg, 9, 650); s5 = await pg.evaluate(SCIAG_STATE)
    await pad_press(pg, 1); r5 = await pg.evaluate("[Sciagawka.isOpen(), Keyboard.isOpen()]")
    await pad_press(pg, 7); await pad_press(pg, 6)
    check('klawiatura deck: bez rzedu podpowiedzi, przyciski pada na klawiszach (L1 X R1 Y L2 R2 B), klawisze kursora ◀ ▶',
          kb[0] and not kb[1] and kb[2] == 'L1 X R1 Y L2 R2 B' and kb[3] == ['Kursor w lewo', 'Kursor w prawo'], kb)
    check('sciagawka deck: przy klawiaturze otwiera „Klawiatura · tu jestes”; B zamyka sciagawke, klawiatura zostaje',
          s5['tab'] == 'Klawiatura · tu jesteś' and 'Usuń znak=X' in s5['rows'] and r5 == [False, True], (s5, r5))
    await pg.evaluate("Keyboard.close && Keyboard.close(false)")
    # physical keyboard on the Deck: F1 opens and closes
    await pg.keyboard.press('F1'); o1 = await pg.evaluate("Sciagawka.isOpen()"); await pg.keyboard.press('Escape'); o2 = await pg.evaluate("Sciagawka.isOpen()")
    check('sciagawka deck: F1 otwiera, Esc zamyka, bez bledow JS', o1 and not o2 and not pg.errs, (o1, o2, pg.errs))
    await ctx.close()
    # computer: an entry in the sidebar, keys instead of the gamepad, no Keyboard tab
    ctx, pg = await deck_page(b, 'history', query='?ui=desktop'); await pg.wait_for_selector('.hrow')
    hd = await pg.evaluate("(() => { const e = document.querySelector('.sciag-hint'); return [e && e.textContent, !!e && !!e.closest('.sidebar')]; })()")
    await pg.keyboard.press('F1'); d = await pg.evaluate(SCIAG_STATE)
    await pg.keyboard.press(']'); d2 = await pg.evaluate(SCIAG_STATE); await pg.keyboard.press('Escape')
    await pg.evaluate("document.querySelector('.hrow').focus()"); await pg.keyboard.press('?'); q1 = await pg.evaluate("Sciagawka.isOpen()"); await pg.keyboard.press('?')
    await pg.evaluate("document.getElementById('hist-search').focus()"); await pg.keyboard.type('?'); q2 = await pg.evaluate("[Sciagawka.isOpen(), document.getElementById('hist-search').value]")
    await pg.evaluate("document.getElementById('hist-search').value = ''")
    await pg.click('.sciag-hint'); c1 = await pg.evaluate("Sciagawka.isOpen()"); await pg.mouse.click(5, 5); c2 = await pg.evaluate("Sciagawka.isOpen()")
    check('sciagawka desktop: „F1: skróty” w pasku bocznym; F1 otwiera na Historii z klawiszami; bez zakladki Klawiatura',
          hd == ['F1: skróty', True] and d['tab'] == 'Historia · tu jesteś' and 'keyboard' not in d['tabs'] and 'Usuń wpis=Delete, Enter' in d['rows'] and not any(r.endswith('=A') or 'L2' in r for r in d['rows']), (hd, d))
    check('sciagawka desktop: ] nastepna zakladka; ? otwiera poza polem tekstowym, w polu wpisuje znak; klik w podpis otwiera, klik obok zamyka',
          d2['tab'] == 'Tryby' and q1 and q2 == [False, '?'] and c1 and not c2 and not pg.errs, (d2['tab'], q1, q2, c1, c2, pg.errs))
    await ctx.close()

async def pad_hold(pg, btn=1, ms=900):
    await pg.evaluate(f"window.__pad.buttons[{btn}] = {{ pressed: true, touched: true, value: 1 }}"); await pg.wait_for_timeout(ms)
    await pg.evaluate(f"window.__pad.buttons[{btn}] = {{ pressed: false, touched: false, value: 0 }}"); await pg.wait_for_timeout(120)

async def tikety_tests(b):
    st = lambda pg: pg.evaluate(TK_STATE)
    ctx, pg = await tk_page(b)
    ok = await until(pg, "document.getElementById('tk-src').textContent.startsWith('Z serwera')", 4000)
    s = await st(pg)
    check('tikety: lista najpierw lokalna, potem z serwera (fidbek_lista)', ok and s['reqs'][0]['body']['typ'] == 'fidbek_lista', s['src'])
    check('tikety: 5 uwag, najnowsza pierwsza, odznaka stanu', s['n'] == 5 and s['rows'] == 5 and s['ids'][0].startswith('1794149970') and s['cur'] == 'W toku', (s['ids'], s['cur']))
    fit = await pg.evaluate(TK_FIT)
    check('tikety: lista miesci sie w 1280x800 bez przewijania, czcionki >= 16 px', not fit, fit)
    check('tikety: dolna linia: B przytrzymaj = wyjscie, ≡ odrzuc, View odswiez', 'przytrzymaj: wyjście' in s['hint'] and '≡odrzuć' in s['hint'] and 'Viewodśwież' in s['hint'], s['hint'])
    check('tikety: podpowiedzi bez sasiadujacych chipow: L1 / R1 z jawnym znakiem, A i X kazdy z wlasnym opisem', 'L1/R1uwaga' in s['hint'] and 'A' not in await pg.evaluate("[...document.querySelectorAll('#tk-hint span')].filter(x => x.querySelectorAll('kbd').length > 1 && !x.querySelector('.tk-sep')).map(x => x.textContent).join('')"), s['hint'])
    check('tikety: puls dla straznika w Rust', s['pulses'] >= 1, s['pulses'])
    # R1 (F8) -> a note with proposals: three selected
    await tk_key(pg, 'F8'); s = await st(pg)
    check('tikety: F8 (R1) = nastepna uwaga, propozycje zaznaczone', s['i'] == 1 and s['cur'] == 'Do zatwierdzenia (3)' and [e['checked'] for e in s['entries']] == ['true'] * 3, (s['i'], s['cur'], s['entries']))
    check('tikety: miniatura zrzutu w podgladzie uwagi', s['shotImg'], s)
    await tk_key(pg, 'F6'); s = await st(pg)
    check('tikety: F6 (Y) = podglad zrzutu na calym ekranie', s['preview'])
    await tk_key(pg, 'F6'); s = await st(pg)
    check('tikety: Y zamyka podglad', not s['preview'])
    await tk_key(pg, 'F6'); await tk_key(pg, 'Escape'); s = await st(pg)
    check('tikety: stuniecie B w podgladzie zamyka podglad i NIE wychodzi', not s['preview'] and s['exited'] == 0 and not s['bye'], (s['preview'], s['exited']))
    # D-pad down + R2: deselect the second proposal
    await tk_key(pg, 'ArrowDown'); await tk_key(pg, 'F9'); s = await st(pg)
    check('tikety: strzalka = wpis, F9 (R2) odznacza propozycje', s['e'] == 1 and [e['checked'] for e in s['entries']] == ['true', 'false', 'true'], s['entries'])
    # editing the first proposal: X (F4), new title, keep (F10)
    await tk_key(pg, 'ArrowUp'); await tk_key(pg, 'F4'); s = await st(pg)
    check('tikety: F4 (X) otwiera edycje propozycji z jej tytulem', s['screen'] == 'edit' and s['title'] == 'Przycisk Pobierz jest za mały', (s['screen'], s['title']))
    fit = await pg.evaluate(TK_FIT)
    check('tikety: edycja miesci sie w 1280x800', not fit, fit)
    check('tikety: podpowiedzi edycji: B przytrzymaj = wyjscie, View wroc', 'przytrzymaj: wyjście' in s['hint'] and 'Viewwróć' in s['hint'], s['hint'])
    await tk_key(pg, 'Escape'); s = await st(pg)
    check('tikety: stuniecie B w edycji wraca do listy (bez zapisu) i NIE wychodzi', s['screen'] == 'list' and s['exited'] == 0, (s['screen'], s['exited']))
    await tk_key(pg, 'F4'); s = await st(pg)
    await pg.fill('#tk-e-title', '  Większy przycisk Pobierz.  ')
    await tk_key(pg, 'F10'); s = await st(pg)
    check('tikety: F10 (≡) zachowuje poprawke propozycji i wraca do listy', s['screen'] == 'list' and 'poprawiona' in s['entries'][0]['text'] and 'Większy przycisk Pobierz' in s['entries'][0]['text'], s['entries'][0])
    # A (Enter) creates the selected ones with the correction
    await tk_key(pg, 'Enter')
    ok = await until(pg, "document.getElementById('tk-msg').textContent.startsWith('✓ Założono')", 4000); s = await st(pg)
    zat = [r for r in s['reqs'] if r['body']['typ'] == 'fidbek_zatwierdz']
    check('tikety: Enter (A) zaklada zaznaczone (0 i 2) z poprawionym tytulem', ok and zat and zat[0]['id'].endswith('-zatw') and zat[0]['body']['wybrane'] == [0, 2]
          and zat[0]['body'].get('zmiany') == [{'nr': 0, 'tytul': 'Większy przycisk Pobierz'}], (s['msg'], zat))
    check('tikety: po zalozeniu uwaga pokazuje tikety (numery)', s['cur'] == 'Założone: 2' and s['entries'][0]['text'].startswith('TASK-90'), (s['cur'], s['entries']))
    # correction of a created ticket (ludilo, TASK-41): description
    await tk_key(pg, 'F8'); s = await st(pg)
    await tk_key(pg, 'Enter'); s = await st(pg)
    check('tikety: A na zalozonym tikecie = popraw', s['screen'] == 'edit' and s['title'] == 'Licznik czasu znika po pauzie', (s['screen'], s['title']))
    await pg.fill('#tk-e-desc', 'Po wznowieniu filmu licznik nie wraca.')
    await tk_key(pg, 'F10')
    ok = await until(pg, "document.getElementById('tk-msg').textContent.startsWith('✓ Poprawiono')", 4000); s = await st(pg)
    pop = [r for r in s['reqs'] if r['body']['typ'] == 'fidbek_popraw']
    check('tikety: zapis poprawki = fidbek_popraw z samym opisem', ok and pop and pop[0]['body'].get('tiket') == 'TASK-41' and pop[0]['body'].get('app') == 'ludilo'
          and pop[0]['body'].get('opis') == 'Po wznowieniu filmu licznik nie wraca.' and 'tytul' not in pop[0]['body'], (s['msg'], pop))
    check('tikety: po zapisie powrot do listy z nowym opisem', s['screen'] == 'list' and 'licznik nie wraca' in s['entries'][0]['text'], s['entries'])
    # dictation L2 (F2): editing + recording, the result appended to the description
    await tk_key(pg, 'F2', 300); s = await st(pg)
    check('tikety: F2 (L2) otwiera edycje i zaczyna dyktowanie', s['screen'] == 'edit' and 'Zakończ' in await pg.text_content('#tk-rec'), s['screen'])
    await tk_key(pg, 'F2', 200)
    ok = await until(pg, "document.getElementById('tk-e-desc').value.length > 'Po wznowieniu filmu licznik nie wraca.'.length", 6000); s = await st(pg)
    check('tikety: wynik dyktowania dopisany do opisu', ok, s['desc'])
    # on-screen keyboard: X opens; B (Escape) leaves the app anyway
    await tk_key(pg, 'F4'); s = await st(pg)
    check('tikety: X w edycji otwiera klawiature ekranowa (Gotowe = View)', s['kbd'] and 'View' in await pg.text_content('.kbd-hints') and 'Zamknij' in await pg.text_content('.kbd-hints'), s['kbd'])
    hfit = await pg.evaluate("() => { const h = document.querySelector('.kbd-hints'), l = h.lastElementChild.getBoundingClientRect(); return l.right <= innerWidth && h.scrollWidth <= h.clientWidth + 1; }")
    check('tikety: podpowiedzi klawiatury mieszcza sie w 1280 px (B Zamknij widoczne)', hfit)
    check('tikety: L2 / R2 w klawiaturze ma jawny znak „/”', '/' in await pg.text_content('.kbd-hints'))
    await tk_key(pg, 'Escape'); s = await st(pg)
    check('tikety: stuniecie B zamyka klawiature ekranowa, nie wychodzi', not s['kbd'] and s['exited'] == 0 and s['screen'] == 'edit', (s['kbd'], s['exited'], s['screen']))
    await tk_key(pg, 'F4'); await pg.keyboard.down('Escape'); await pg.wait_for_timeout(450); s = await st(pg)
    check('tikety: w trakcie przytrzymania B widac pasek wyjscia z opisem', s['hold'] and s['exited'] == 0 and 'Trzymaj dalej' in await pg.text_content('#tk-hold'), s['hold'])
    await pg.keyboard.up('Escape'); await pg.wait_for_timeout(150); s = await st(pg)
    check('tikety: puszczenie B przed czasem anuluje wyjscie (pasek znika)', not s['hold'] and s['exited'] == 0 and not s['bye'], (s['hold'], s['exited']))
    await tk_key(pg, 'F4', 200)
    await tk_hold(pg); s = await st(pg)
    check('tikety: przytrzymanie B przy otwartej klawiaturze wychodzi z aplikacji', s['exited'] == 1 and s['bye'] and not s['kbd'], (s['exited'], s['bye'], s['kbd']))
    check('tikety: szkic poprawki zostaje po wyjsciu', await pg.evaluate("!!localStorage.getItem('diktilo.tikety.szkic')"))
    check('tikety: bez bledow strony', not pg.errs, pg.errs)
    await ctx.close()

    # gamepad (Gamepad API): R1 next, B leaves at once, also during sending (?tikety=wolno)
    ctx, pg = await tk_page(b, '?ui=deck&tikety=wolno')
    await pad_press(pg, 5); s = await st(pg)
    check('tikety pad: R1 = nastepna uwaga', s['i'] == 1, s['i'])
    await pad_press(pg, 0); await pg.wait_for_timeout(150); s = await st(pg)
    check('tikety pad: A zaklada (wysylka trwa)', s['msg'].startswith('Zakładam'), s['msg'])
    await pad_press(pg, 1); s = await st(pg)
    check('tikety pad: stuniecie B w trakcie wysylki NIE wychodzi', s['exited'] == 0 and not s['bye'], (s['exited'], s['bye']))
    await pad_hold(pg, 1, 900); s = await st(pg)
    check('tikety pad: przytrzymanie B w trakcie wysylki wychodzi z aplikacji', s['exited'] == 1 and s['bye'], (s['exited'], s['bye']))
    await ctx.close()

    # server error: the local list stays, B still leaves
    ctx, pg = await tk_page(b, '?ui=deck&tikety=blad')
    ok = await until(pg, "document.getElementById('tk').dataset.src === 'error'", 4000); s = await st(pg)
    check('tikety: blad serwera listy = komunikat, lista lokalna zostaje', ok and s['n'] == 5 and 'odmówił' in s['src'], s['src'])
    await tk_key(pg, 'Escape'); s = await st(pg)
    check('tikety: stuniecie B na liscie po bledzie tylko przypomina, jak wyjsc', s['exited'] == 0 and 'przytrzymaj B' in s['msg'], (s['exited'], s['msg']))
    await tk_hold(pg); s = await st(pg)
    check('tikety: przytrzymanie B po bledzie wychodzi', s['exited'] == 1)
    await ctx.close()

    # rejecting a mis-recorded note: ≡ -> question -> A (with tickets: fidbek_anuluj) / View, B = no
    ctx, pg = await tk_page(b, '?ui=deck')
    await until(pg, "document.getElementById('tk-src').textContent.startsWith('Z serwera')", 4000)
    await tk_key(pg, 'F10'); s = await st(pg)
    check('tikety: ≡ na liscie otwiera pytanie o odrzucenie biezacej uwagi', s['confirm'] and 'Odrzucić tę uwagę?' in await pg.text_content('#tk-confirm') and 'Skrót Steam' not in await pg.text_content('#tk-confirm-quote'), s['confirm'])
    check('tikety: pytanie mowi, co sie stanie (bez tiketow: znika z listy)', 'Uwaga zniknie z listy' in await pg.text_content('#tk-confirm-what'), await pg.text_content('#tk-confirm-what'))
    check('tikety: pytanie miesci sie w 1280x800, czcionki >= 16 px', not await pg.evaluate(TK_FIT) and await pg.evaluate("(() => { const r = document.querySelector('.tk-confirm-box').getBoundingClientRect(); return r.left >= 0 && r.right <= innerWidth && r.bottom <= innerHeight; })()"))
    await tk_key(pg, 'F8'); await tk_key(pg, 'ArrowDown'); s = await st(pg)
    check('tikety: przy pytaniu pozostale przyciski nic nie robia', s['confirm'] and s['i'] == 0, (s['confirm'], s['i']))
    await tk_key(pg, 'Escape'); s = await st(pg)
    check('tikety: B przy pytaniu = nie (uwaga zostaje, aplikacja nie wychodzi)', not s['confirm'] and s['n'] == 5 and s['exited'] == 0 and not s['dismissed'], (s['confirm'], s['n'], s['exited']))
    await tk_key(pg, 'F10'); await tk_key(pg, 'F5'); s = await st(pg)
    check('tikety: View przy pytaniu = nie', not s['confirm'] and s['n'] == 5 and not s['dismissed'], (s['confirm'], s['n']))
    first_id = s['ids'][0]
    await tk_key(pg, 'F10'); await tk_key(pg, 'Enter', 300); s = await st(pg)
    check('tikety: A przy pytaniu odrzuca uwage: znika z listy, znacznik w stanie, komunikat', not s['confirm'] and s['n'] == 4 and first_id not in s['ids'] and s['dismissed'] == [first_id] and 'odrzucona' in s['msg'], (s['n'], s['dismissed'], s['msg']))
    check('tikety: odrzucenie uwagi bez tiketow nie wysyla zadnej prosby anulowania', not [r for r in s['reqs'] if r['body']['typ'] == 'fidbek_anuluj'])
    await tk_key(pg, 'F8'); await tk_key(pg, 'F10'); s = await st(pg)
    check('tikety: uwaga z zalozonym tiketem: pytanie wymienia go i mowi o archiwum', s['confirm'] and 'TASK-41' in await pg.text_content('#tk-confirm-what') and 'archiwum' in await pg.text_content('#tk-confirm-what'), await pg.text_content('#tk-confirm-what'))
    await tk_key(pg, 'Enter', 500)
    ok = await until(pg, "Tikety.state().items.length === 3", 4000); s = await st(pg)
    anul = [r for r in s['reqs'] if r['body']['typ'] == 'fidbek_anuluj']
    check('tikety: A = fidbek_anuluj dla kazdego tiketu uwagi, potem odrzucenie', ok and anul and anul[0]['body'].get('tiket') == 'TASK-41' and anul[0]['body'].get('app') == 'ludilo' and len(s['dismissed']) == 2, (anul, s['dismissed']))
    # refreshing the list from the server does not restore rejected ones
    await tk_key(pg, 'F5')
    await until(pg, "document.getElementById('tk-src').textContent.startsWith('Z serwera')", 4000); await pg.wait_for_timeout(200); s = await st(pg)
    check('tikety: odrzucone uwagi nie wracaja po odswiezeniu z serwera', s['n'] == 3 and not set(s['dismissed']) & set(s['ids']), (s['n'], s['ids']))
    check('tikety: bez bledow strony (odrzucanie)', not pg.errs, pg.errs)
    await ctx.close()

    # rejecting: a marker write error leaves the note on the list with a message
    ctx, pg = await tk_page(b, '?ui=deck&tikety=odrzuc-blad')
    await tk_key(pg, 'F10'); await tk_key(pg, 'Enter', 400); s = await st(pg)
    check('tikety: blad odrzucenia = komunikat, uwaga zostaje, pytanie zamkniete', not s['confirm'] and s['n'] == 5 and 'brak miejsca' in s['msg'] and 'zostaje na liście' in s['msg'], (s['n'], s['msg']))
    await ctx.close()

    # holding B shows the bar and leaves after the time (the Escape key from the Steam Input layout)
    ctx, pg = await tk_page(b, '?ui=deck')
    await pg.keyboard.down('Escape'); await pg.wait_for_timeout(400); s = await st(pg)
    check('tikety: po chwili trzymania B pojawia sie pasek wyjscia (jeszcze nie wyszlo)', s['hold'] and s['exited'] == 0 and s['holdScale'].startswith('scaleX(0.'), (s['hold'], s['exited'], s['holdScale']))
    await pg.wait_for_timeout(500); s = await st(pg)
    check('tikety: przytrzymanie B ≥ progu wychodzi z aplikacji nawet przed puszczeniem', s['exited'] == 1 and s['bye'], (s['exited'], s['bye']))
    await pg.keyboard.up('Escape'); await pg.wait_for_timeout(150); s = await st(pg)
    check('tikety: puszczenie B po wyjsciu nie robi dodatkowego kroku ani drugiego wyjscia', s['exited'] == 1, s['exited'])
    await ctx.close()

    # gamepad: a quick tap of B on the list does not leave; holding leaves
    ctx, pg = await tk_page(b, '?ui=deck')
    await pad_press(pg, 1); s = await st(pg)
    check('tikety pad: stuniecie B na liscie nie wychodzi i podpowiada jak wyjsc', s['exited'] == 0 and not s['bye'] and 'przytrzymaj B' in s['msg'], (s['exited'], s['msg']))
    await pad_hold(pg, 1, 900); s = await st(pg)
    check('tikety pad: przytrzymanie B wychodzi z aplikacji', s['exited'] == 1 and s['bye'], (s['exited'], s['bye']))
    await ctx.close()

    # empty list
    ctx, pg = await tk_page(b, '?ui=deck&tikety=pusto')
    s = await st(pg)
    check('tikety: pusta lista = podpowiedz o skrocie fidbeku', s['n'] == 0 and 'L4 + R4' in await pg.text_content('#tk-empty') and not await pg.evaluate(TK_FIT))
    await ctx.close()

async def run():
    async with async_playwright() as p:
        # CHROMIUM_PATH: your own browser, when playwright has no downloaded chromium (e.g. /snap/bin/chromium)
        b = await p.chromium.launch(executable_path=os.environ.get('CHROMIUM_PATH') or None, args=['--no-sandbox'] if os.environ.get('CHROMIUM_PATH') else [])
        if os.environ.get('DIKTILO_UI_ONLY') == 'deck':   # window sections after the desktop tests (service, shortcut, Deck, Start, pad, cheat sheet)
            for fn in [service_tests, shortcut_tests, history_refresh_tests, deck_tests, start_deck_tests, sciag_tests, pad_tests, dict_tests]: await fn(b)
            await b.close(); return
        if os.environ.get('DIKTILO_UI_ONLY') == 'sciag':   # a quick run of only the shortcut cheat sheet tests
            await sciag_tests(b); await b.close(); return
        if os.environ.get('DIKTILO_UI_ONLY') == 'pad':   # a quick run of only the gamepad tests
            await pad_tests(b); await deck_tests(b); await b.close(); return
        if os.environ.get('DIKTILO_UI_ONLY') == 'dict':   # a quick run of only the Vocabulary tests (+ Deck Modes, because they share tabs)
            pr = []; await deck_modes_tests(b, pr); check('tryby deck: kazda strona miesci sie w 1280x800', not pr, pr); await dict_tests(b); await b.close(); return
        if os.environ.get('DIKTILO_UI_ONLY') == 'fidbek':   # a quick run of only the Feedback tests
            await fidbek_tests(b); await b.close(); return
        if os.environ.get('DIKTILO_UI_ONLY') == 'tikety':   # a quick run of only the Tikety app tests (TASK-86)
            await tikety_tests(b); await b.close(); return
        if os.environ.get('DIKTILO_UI_ONLY') == 'settings':   # a quick run of only the Settings tests (Deck + desktop)
            pr = []; await deck_settings_tests(b, pr); check('ustawienia deck: kazda strona miesci sie w 1280x800', not pr, pr); await b.close(); return
        pg = await fresh(b)
        # ---------- validation logic ----------
        r = await pg.evaluate("""() => {
          const V = Validate, base = {speaches_url:'http://x:1', model:'m', llm_endpoint:'', hotkey:'F9', hotkey_mode:'toggle', hotkey_backend:'auto',
            hotkey_max_recording_secs:120, hotkey_debounce_ms:30, paste_mode:'type', paste_shortcut:'ctrl_v', language:null, audio_device:null};
          const f = (o) => V.validateConfig(Object.assign({}, base, o)).map(e => e.field);
          const T = (o) => V.validateTarget(Object.assign({id:'a', name:'A', icon:'', type:'file', directory:'~/x', filename_template:'{date}-{slug}'}, o)).map(e => e.field.split('.').pop());
          return {
            ok: f({}), url: f({speaches_url:'ftp://x'}), model: f({model:' '}), llm: f({llm_endpoint:'x.y'}), hk: f({hotkey:'Ctrl++'}), hk2: f({hotkey:'Ctrl+Alt+Space'}),
            hk3: f({hotkey:'Hyper+X'}), max: f({hotkey_max_recording_secs:0}), deb: f({hotkey_debounce_ms:1001}), lang: f({language:'Polish'}), langok: f({language:'auto'}),
            key: f({llm_api_key:'a\\u0001b'}), prompt: f({llm_system_prompt:'x'.repeat(8001)}),
            fold: V.fold('ŻÓŁĆ Gęślą'), slug: V.slug('Spotkanie przeniesione, Żółć!', 40), slug2: V.slug('???', 40),
            tOk: T({}), tDots: T({directory:'~/a/../b'}), tRel: T({directory:'doc'}), tTok: T({filename_template:'{foo}'}), tSlash: T({filename_template:'a/b'}),
            tDot: T({filename_template:'.x'}), tLegacy: T({directory:'~/.local/state/diktilo/x'}), tNew: T({directory:'~/.local/state/diktilo-gui'}),
            tId: T({id:'Bad Id'}), tUrl: T({type:'url', template:'ftp://x'}), tUrlOk: T({type:'url', template:'https://x/{slug}'}), tCmd: T({type:'command', command:' '}),
            fn: V.renderFilename('{datetime}-{slug}', new Date(2026,9,7,14,5,9), 'Dzień dobry', 'markdown'), fn2: V.renderFilename('n', new Date(), 'x', 'plain_text'),
            mode: V.validateMode({id:'m', name:'M', output:'file'}, []).map(e=>e.field.split('.').pop()), mode2: V.validateMode({id:'m', name:'M', output:'paste', save_target:'t'}, []).map(e=>e.field.split('.').pop()),
            mode3: V.validateMode({id:'m', name:'M', output:'url', save_target:'t'}, [{id:'t', type:'file'}]).map(e=>e.field.split('.').pop())
          }; }""")
        check('config: poprawny = brak bledow', r['ok'] == [], r['ok'])
        check('config: bledy pol', r['url'] == ['speaches_url'] and r['model'] == ['model'] and r['llm'] == ['llm_endpoint'] and r['hk'] == ['hotkey'] and r['hk3'] == ['hotkey']
              and r['max'] == ['hotkey_max_recording_secs'] and r['deb'] == ['hotkey_debounce_ms'] and r['lang'] == ['language'] and r['key'] == ['llm_api_key'] and r['prompt'] == ['llm_system_prompt'])
        check('config: skrot Ctrl+Alt+Space i jezyk auto OK', r['hk2'] == [] and r['langok'] == [])
        check('fold/slug jak util.rs', r['fold'] == 'zolc gesla' and r['slug'] == 'spotkanie-przeniesione-zolc' and r['slug2'] == 'notatka', (r['fold'], r['slug']))
        check('cel: poprawny', r['tOk'] == [] and r['tNew'] == [] and r['tUrlOk'] == [])
        check('cel: katalog (.., wzgledny, legacy)', r['tDots'] == ['directory'] and r['tRel'] == ['directory'] and r['tLegacy'] == ['directory'])
        check('cel: szablon (znacznik, /, kropka)', r['tTok'] == ['filename_template'] and r['tSlash'] == ['filename_template'] and r['tDot'] == ['filename_template'])
        check('cel: id/url/polecenie', r['tId'] == ['id'] and r['tUrl'] == ['template'] and r['tCmd'] == ['command'])
        check('render_filename', r['fn'] == '2026-10-07_14-05-09-dzien-dobry.md' and r['fn2'] == 'n.txt', (r['fn'], r['fn2']))
        check('tryb: wymaga celu / nie uzywa / zly rodzaj', r['mode'] == ['save_target'] and r['mode2'] == ['save_target'] and r['mode3'] == ['save_target'], (r['mode'], r['mode2'], r['mode3']))

        # ---------- mock + bridge mapping (Rust commands) ----------
        r = await pg.evaluate("""async () => {
          const out = {}, inv = (c, a) => MockBackend.invoke(c, a).then(v => ({v}), e => ({e}));
          let cfg = (await inv('get_config')).v; out.keyMasked = cfg.llm_api_key; out.keyNull = cfg.speaches_api_key; out.leak = JSON.stringify(cfg).includes('mock-secret');
          let res = await Bridge.setConfig({model: 'Systran/x'}); out.setOk = res.ok; cfg = await Bridge.getConfig(); out.model = cfg.model; out.keyKept = cfg.llm_api_key; out.leak2 = JSON.stringify(cfg).includes('mock-secret');
          res = await Bridge.setConfig({speaches_url: 'ftp://x'}); out.badOk = res.ok; out.badErr = res.errors.map(e => e.field);
          res = await Bridge.setConfig({speaches_api_key: 'abc'}); cfg = await Bridge.getConfig(); out.newKey = cfg.speaches_api_key; out.leak3 = JSON.stringify(cfg).includes('abc');
          res = await Bridge.setConfig({speaches_api_key: null}); cfg = await Bridge.getConfig(); out.clearedKey = cfg.speaches_api_key;
          res = await Bridge.setConfig({llm_api_key: '***'}); out.starOk = res.ok;
          // modes
          let f = await Bridge.listModes(); out.modes0 = f.modes.length; out.def = f.default_mode;
          res = await Bridge.addMode({id: 'test1', name: 'Test', icon: '', output: 'paste', enhance: true}); out.add = res.ok && res.file.modes.length === out.modes0 + 1;
          res = await Bridge.addMode({id: 'test1', name: 'Dup', output: 'paste', enhance: false}); out.dup = res.errors.map(e => e.field + ':' + e.message);
          res = await Bridge.addMode({id: 'Bad Id', name: 'X', output: 'paste', enhance: false}); out.badId = res.errors.map(e => e.field);
          res = await Bridge.addMode({id: 'f1', name: 'F', output: 'file', enhance: false}); out.needTarget = res.errors.map(e => e.field);
          res = await Bridge.updateMode({id: 'test1', name: 'Test2', output: 'clipboard', enhance: false}); out.upd = res.ok && res.file.modes.find(m => m.id === 'test1').name === 'Test2';
          res = await Bridge.updateMode({id: 'nie-ma', name: 'X', output: 'paste', enhance: false}); out.nf = res.ok + ':' + res.message;
          res = await Bridge.setDefaultMode('test1'); out.newDef = res.file.default_mode;
          res = await Bridge.removeMode('test1'); out.afterDel = res.file.default_mode; out.firstMode = res.file.modes[0].id;
          res = await Bridge.removeTarget('obsidian-inbox'); out.usedTarget = res.errors.map(e => e.message);
          res = await Bridge.addTarget({id: 'tg', name: 'T', type: 'file', directory: '~/a/../b', filename_template: '{x}', format: 'markdown', append: false}); out.tErr = res.errors.map(e => e.field);
          res = await Bridge.addTarget({id: 'tg', name: 'T', type: 'url', template: 'https://a/b'}); out.tAdd = res.ok;
          res = await Bridge.removeTarget('tg'); out.tDel = res.ok && !res.file.targets.some(t => t.id === 'tg');
          res = await Bridge.reorderModes(['dziennik', 'esperanto', 'email', 'notatki', 'schowek', 'wklej']); out.order = res.file.modes.map(m => m.id).join(',');
          // history
          out.count = await Bridge.historyCount(''); let p = await Bridge.historyList({offset: 0, limit: 5}); out.page = p.items.length; out.total = p.total; out.fields = Object.keys(p.items[0]).sort().join(',');
          p = await Bridge.historyList({query: 'ŻEBY ODPISAĆ', limit: 3}); out.foldHit = p.total > 0 && /żeby odpisać/i.test(p.items[0].final_text);
          p = await Bridge.historyList({query: 'zeby odpisac', limit: 3}); out.foldHit2 = p.total;
          out.cq = await Bridge.historyCount('zeby odpisac'); p = await Bridge.historyList({offset: 4990, limit: 50}); out.tail = p.items.length;
          const id = (await Bridge.historyList({limit: 1})).items[0].id; await Bridge.historyDelete(id); out.afterHdel = await Bridge.historyCount('');
          out.delNF = await Bridge.historyDelete(id).then(() => 'ok', e => e.kind);
          return out; }""")
        check('get_config: klucz zamaskowany, brak wycieku', r['keyMasked'] == '***' and r['keyNull'] is None and not r['leak'] and not r['leak2'] and not r['leak3'], (r['keyMasked'], r['keyNull']))
        check('set_config: scalanie patcha, klucz zachowany', r['setOk'] and r['model'] == 'Systran/x' and r['keyKept'] == '***' and r['starOk'])
        check('set_config: blad pola', (not r['badOk']) and r['badErr'] == ['speaches_url'], r['badErr'])
        check('set_config: nowy klucz -> *** , usuniecie -> null', r['newKey'] == '***' and r['clearedKey'] is None)
        check('tryby: add/update/dup/id/wymaga celu', r['add'] and r['upd'] and r['dup'][0].startswith('modes[test1].id') and r['badId'] == ['modes[Bad Id].id'] and r['needTarget'] == ['modes[f1].save_target'], (r['dup'], r['badId'], r['needTarget']))
        check('tryby: not_found jako komunikat', r['nf'].startswith('false:') and 'nie-ma' in r['nf'], r['nf'])
        check('tryb domyslny: ustaw, usuniecie domyslnego -> pierwszy', r['newDef'] == 'test1' and r['afterDel'] == r['firstMode'] == 'wklej', (r['afterDel'], r['firstMode']))
        check('cele: uzywany nie do usuniecia; bledy pol; add/remove', r['usedTarget'] and 'Notatki' in r['usedTarget'][0] and r['tErr'] == ['targets[tg].directory', 'targets[tg].filename_template'] and r['tAdd'] and r['tDel'], (r['usedTarget'], r['tErr']))
        check('kolejnosc (mock)', r['order'] == 'dziennik,esperanto,email,notatki,schowek,wklej')
        check('historia: pola Rust, 5000, strony', r['count'] == 5000 and r['page'] == 5 and r['total'] == 5000 and r['tail'] == 10 and r['fields'] == 'duration_secs,final_text,id,language,mode,raw_text,source,time', r['fields'])
        check('historia: szukanie bez wielkosci liter i diakrytykow', r['foldHit'] and r['foldHit2'] > 0 and r['cq'] == r['foldHit2'], r['foldHit2'])
        check('historia: usuniecie + not_found', r['afterHdel'] == 4999 and r['delNF'] == 'not_found')

        # ---------- Settings: UI ----------
        pg = await fresh(b, 'settings')
        check('ustawienia: pola hasel typu password, puste', await pg.evaluate("[...document.querySelectorAll('input[type=password]')].every(i => i.value === '') && document.querySelectorAll('input[type=password]').length === 2"))
        n_inputs = await pg.evaluate("document.querySelectorAll('#main input, #main select, #main textarea, #main [role=switch]').length")
        check('ustawienia: wszystkie pola configu (>= 20 kontrolek)', n_inputs >= 20, n_inputs)
        url = pg.get_by_label('Adres serwera speaches')
        await url.fill('ftp://zly'); await url.dispatch_event('change'); await pg.wait_for_timeout(150)
        check('ustawienia: zly URL -> komunikat + aria-invalid, brak zapisu',
              await url.get_attribute('aria-invalid') == 'true' and 'http' in (await pg.locator('[data-field=speaches_url] .field-error').inner_text())
              and (await pg.evaluate("Bridge.getConfig().then(c => c.speaches_url)")) == 'http://100.64.0.10:8000')
        await url.fill('https://stt.example.net'); await url.dispatch_event('change'); await pg.wait_for_timeout(150)
        check('ustawienia: poprawny URL zapisany, blad znika', await url.get_attribute('aria-invalid') is None and (await pg.evaluate("Bridge.getConfig().then(c => c.speaches_url)")) == 'https://stt.example.net')
        num = pg.get_by_label('Maksymalna długość nagrania (s)'); await num.fill('0'); await num.dispatch_event('change'); await pg.wait_for_timeout(100)
        check('ustawienia: liczba poza zakresem odrzucona', await num.get_attribute('aria-invalid') == 'true')
        key = pg.get_by_label('Klucz API serwera')
        await key.fill('sekretny-klucz-123'); await key.dispatch_event('change'); await pg.wait_for_timeout(200)
        html = await pg.content()
        check('klucz: po zapisie pole puste, chip/placeholder "ustawiony", sekretu nie ma w DOM', 'sekretny-klucz-123' not in html and await key.input_value() == '' and 'Zapisany' in (await key.get_attribute('placeholder')))
        check('klucz: backend zwraca ***', await pg.evaluate("Bridge.getConfig().then(c => c.speaches_api_key)") == '***')
        # capturing the shortcut
        await pg.get_by_role('button', name='Przechwyć').click(); await pg.keyboard.press('Control+Shift+KeyK'); await pg.wait_for_timeout(200)
        check('skrot: przechwycony i zapisany', await pg.evaluate("Bridge.getConfig().then(c => c.hotkey)") == 'Ctrl+Shift+K', await pg.evaluate("Bridge.getConfig().then(c => c.hotkey)"))
        # replacements
        await pg.get_by_role('button', name='Dodaj zamianę').click()
        await pg.get_by_label('Oryginał 3').fill('foo'); await pg.get_by_label('Zamiennik 3').fill('Bar'); await pg.get_by_label('Zamiennik 3').dispatch_event('change'); await pg.wait_for_timeout(150)
        check('zamiany: dodana', await pg.evaluate("Bridge.getConfig().then(c => JSON.stringify(c.replacements[2]))") == '["foo","Bar"]')
        # pasting: the shortcut inactive except for ctrl_v
        dis = await pg.get_by_label('Skrót wklejania', exact=True).is_disabled()
        check('paste_shortcut wylaczony przy paste_mode=type', dis)
        # F1 (TASK-57): the field pointing to a program (local_server_path) read-only, the mock rejects a change
        srv = pg.locator('[data-field=local_server_path] input')
        check('chronione: local_server_path tylko do odczytu z wyjasnieniem',
              await srv.count() == 1 and await srv.get_attribute('readonly') is not None
              and 'config.toml' in await pg.locator('[data-field=local_server_path]').inner_text(), await srv.count())
        r = await pg.evaluate("""async () => {
          const before = (await Bridge.getConfig()).local_server_path;
          const res = await Bridge.setConfig({local_server_path: '/tmp/dowolny-program', engine: 'local'});
          const after = await Bridge.getConfig();
          const same = await Bridge.setConfig({local_server_path: before, engine: 'local'});
          return {ok: res.ok, f: (res.errors || []).map(e => e.field), msg: (res.errors || [])[0] && res.errors[0].message,
                  after: after.local_server_path, before, engine: after.engine, sameOk: same.ok, engine2: (await Bridge.getConfig()).engine};
        }""")
        check('chronione: mock odrzuca zmiane local_server_path (jak rdzen), nic nie zapisuje',
              r['ok'] is False and r['f'] == ['local_server_path'] and 'config.toml' in (r['msg'] or '') and r['after'] == r['before'] and r['engine'] == 'speaches', r)
        check('chronione: niezmieniona sciezka + przelaczenie silnika OK', r['sameOk'] and r['engine2'] == 'local', r)
        # Audit after TASK-57 (A1): audio_device -> `arecord -D`; the ALSA tee/file strings execute commands / overwrite files.
        # The mock rejects them with the same message as the core (config::AUDIO_DEVICE_MESSAGE), saves nothing.
        r = await pg.evaluate("""async () => {
          const before = (await Bridge.getConfig()).audio_device;
          const out = [];
          for (const d of ['tee:null,|touch /tmp/x,raw', 'file:/home/x/.bashrc,raw', ' tee:null,|x', 'plug:tee', '$(id)']) {
            const res = await Bridge.setConfig({audio_device: d});
            out.push({ok: res.ok, f: (res.errors || []).map(e => e.field), msg: (res.errors || [])[0] && res.errors[0].message});
          }
          const after = (await Bridge.getConfig()).audio_device;
          const good = await Bridge.setConfig({audio_device: 'hw:CARD=PCH,DEV=0'});
          const pw = await Bridge.setConfig({audio_device: 'alsa_input.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__Internal_Mic__source'});
          const cleared = await Bridge.setConfig({audio_device: null});
          return {out, before, after, good: good.ok, pw: pw.ok, cleared: cleared.ok};
        }""")
        rust_src = open(os.path.join(ROOT, '..', 'crates', 'diktilo-core', 'src', 'config.rs'), encoding='utf-8').read()
        m = re.search(r'pub const AUDIO_DEVICE_MESSAGE: &str =\s*"((?:[^"\\]|\\.)*)";', rust_src, re.S)
        rust_msg = re.sub(r'\\\n\s*', '', m.group(1)) if m else None
        check('audio_device: mock odrzuca wtyczki ALSA tee/file (jak rdzen), ten sam komunikat, nic nie zapisuje',
              all((not o['ok']) and o['f'] == ['audio_device'] and o['msg'] == rust_msg for o in r['out']) and r['after'] == r['before'],
              (r, rust_msg))
        check('audio_device: hw:CARD=… i wezel PipeWire przechodza', r['good'] and r['pw'] and r['cleared'], r)
        eng = pg.locator('[data-field=engine] select')
        check('silnik: wybor speaches/local (select), lokalne pola edytowalne', await eng.count() == 1
              and await pg.locator('[data-field=local_model] input').get_attribute('readonly') is None)
        # unknown field (a newer core) -> read-only, no editing
        await pg.evaluate("Bridge.setConfig({nowe_pole: 'x'}).then(() => App.show('settings'))")
        await pg.wait_for_selector('[data-field=nowe_pole]', timeout=5000)
        unk = pg.locator('[data-field=nowe_pole] input')
        check('nieznane pole: tylko do odczytu', await unk.count() == 1 and await unk.get_attribute('readonly') is not None, await unk.count())
        check('ustawienia: 0 bledow konsoli', pg.errs == [], pg.errs)

        # ---------- Modes: UI ----------
        pg = await fresh(b, 'modes')
        check('tryby: 6 kart i 3 cele', await pg.locator('.mode-card').count() == 6 and await pg.locator('ul.list > li').count() == 3)
        await pg.get_by_role('button', name='Nowy tryb').first.click(); await pg.wait_for_timeout(150)
        await pg.get_by_label('Nazwa', exact=True).fill('Mój Dziennik żółć'); 
        check('tryb: id z nazwy', await pg.get_by_label('Identyfikator', exact=True).input_value() == 'moj-dziennik-zolc')
        await pg.get_by_label('Dokąd trafia tekst').select_option('file')
        await pg.get_by_role('button', name='Zapisz', exact=True).click(); await pg.wait_for_timeout(100)
        check('tryb: plik bez celu -> blad pola', await pg.locator('[data-field=save_target] .field-error').is_visible())
        await pg.get_by_label('Cel zapisu', exact=True).select_option('obsidian-inbox')
        await pg.get_by_role('button', name='Zapisz', exact=True).click(); await pg.wait_for_selector('.mode-card'); await pg.wait_for_timeout(100)
        check('tryb: dodany (7 kart)', await pg.locator('.mode-card').count() == 7)
        await pg.locator('.mode-card', has_text='Mój Dziennik').get_by_role('button', name='Ustaw jako domyślny').click(); await pg.wait_for_timeout(200)
        check('tryb: domyslny', await pg.evaluate("Bridge.listModes().then(f => f.default_mode)") == 'moj-dziennik-zolc')
        await pg.locator('#edit-moj-dziennik-zolc').click(); await pg.wait_for_timeout(100)
        await pg.get_by_role('button', name='Usuń tryb').click(); check('usuwanie wymaga potwierdzenia', await pg.get_by_role('button', name='Potwierdź usunięcie').count() == 1)
        await pg.get_by_role('button', name='Potwierdź usunięcie').click(); await pg.wait_for_selector('.mode-card'); await pg.wait_for_timeout(100)
        check('tryb: usuniety, domyslny wraca', await pg.locator('.mode-card').count() == 6 and await pg.evaluate("Bridge.listModes().then(f => f.default_mode)") == 'wklej')
        # save target
        await pg.get_by_role('button', name='Nowy cel zapisu').click(); await pg.wait_for_timeout(100)
        await pg.get_by_label('Nazwa', exact=True).fill('Test cel'); await pg.get_by_label('Szablon nazwy pliku').fill('{foo}')
        await pg.get_by_role('button', name='Zapisz', exact=True).click(); await pg.wait_for_timeout(100)
        check('cel: nieznany znacznik -> blad', 'znacznik' in (await pg.locator('[data-field=filename_template] .field-error').inner_text()))
        await pg.get_by_role('button', name='Wstaw {datetime}').click()
        await pg.get_by_label('Szablon nazwy pliku').fill('{datetime}-{slug}')
        check('cel: podglad nazwy', 'spotkanie-przeniesione-na-czwartek.md' in await pg.locator('.preview').inner_text())
        await pg.get_by_label('Katalog').fill('~/Dokumenty/diktilo')
        await pg.get_by_role('button', name='Zapisz', exact=True).click(); await pg.wait_for_selector('.mode-card'); await pg.wait_for_timeout(100)
        check('cel: dodany', await pg.locator('ul.list > li').count() == 4)
        # deleting a used target -> a message
        await pg.locator('#edit-t-obsidian-inbox').click(); await pg.get_by_role('button', name='Usuń cel').click(); await pg.get_by_role('button', name='Potwierdź usunięcie').click(); await pg.wait_for_timeout(150)
        check('cel uzywany: komunikat z backendu', 'używany' in (await pg.locator('.form-error').inner_text()))
        check('tryby: 0 bledow konsoli', pg.errs == [], pg.errs)

        # ---------- hidden features (TASK-63.11): detectors, component, the Modes screen ----------
        pg = await fresh(b)
        r = await pg.evaluate("""() => {
          const F = Features, D = F.detectors, mk = (o) => Object.assign({id:'a', name:'A', icon:'', output:'paste', enhance:true}, o);
          const file = (modes, targets) => ({default_mode: modes[0] && modes[0].id, modes, targets: targets || []});
          const out = {
            empty: [D.modes({default_mode:null, modes:[], targets:[]}), D.saveTargets({default_mode:null, modes:[], targets:[]})],
            clean: [D.modes(file([mk({id:'wklej'})])), D.saveTargets(file([mk()]))],
            two: D.modes(file([mk(), mk({id:'b'})])),
            changedOut: D.modes(file([mk({output:'clipboard'})])), changedAi: D.modes(file([mk({enhance:false})])),
            changedPrompt: D.modes(file([mk({llm_prompt:'x'})])), changedLang: D.modes(file([mk({language:'pl'})])),
            target: D.saveTargets(file([mk()], [{id:'t', type:'url', template:'https://x'}])),
            outFile: D.saveTargets(file([mk({output:'file', save_target:'t'})])),
            nullSafe: [D.modes(null), D.saveTargets(undefined)]
          };
          F.reset(); out.def = [F.isEnabled('modes'), F.isEnabled('saveTargets'), F.hasExplicit('modes')];
          out.mig1 = F.runMigrationOnce(file([mk(), mk({id:'b'})]), D);                     // modes yes, saveTargets no
          out.afterMig = [F.isEnabled('modes'), F.isEnabled('saveTargets')];
          out.mig2 = F.runMigrationOnce(file([mk()], [{id:'t', type:'url', template:'https://x'}]), D);   // migracja tylko raz
          out.afterMig2 = F.isEnabled('saveTargets');
          F.reset(); F.setEnabled('modes', false);                                           // an explicit value is not overwritten
          out.mig3 = F.runMigrationOnce(file([mk(), mk({id:'b'})], [{id:'t', type:'file'}]), D);
          out.afterMig3 = [F.isEnabled('modes'), F.hasExplicit('modes'), F.isEnabled('saveTargets')];
          const ls = Object.keys(localStorage).filter(k => k.startsWith('diktilo.feature')).sort();
          out.keys = ls;
          F.reset();
          // localStorage throws -> a fallback in memory
          const orig = Storage.prototype.setItem, origG = Storage.prototype.getItem;
          Storage.prototype.setItem = function () { throw new Error('zablokowane'); }; Storage.prototype.getItem = function () { throw new Error('zablokowane'); };
          try { F.setEnabled('modes', true); out.memFallback = F.isEnabled('modes') && F.hasExplicit('modes'); }
          finally { Storage.prototype.setItem = orig; Storage.prototype.getItem = origG; }
          F.reset(); return out; }""")
        check('features: pusty ModesFile -> oba false; jeden czysty tryb -> false', r['empty'] == [False, False] and r['clean'] == [False, False] and r['nullSafe'] == [False, False], (r['empty'], r['clean']))
        check('features: modes = >1 tryb albo zmieniony jedyny (wyjscie/AI/prompt/jezyk)', r['two'] and r['changedOut'] and r['changedAi'] and r['changedPrompt'] and r['changedLang'])
        check('features: saveTargets = jest cel albo wyjscie file/command/url', r['target'] and r['outFile'])
        check('features: domyslnie wylaczone, brak jawnej wartosci', r['def'] == [False, False, False], r['def'])
        check('features: migracja raz, wlacza tylko wykryte', r['mig1'] == ['modes'] and r['afterMig'] == [True, False] and r['mig2'] == [] and r['afterMig2'] is False, (r['mig1'], r['afterMig'], r['mig2']))
        check('features: migracja nie nadpisuje jawnej wartosci; klucze z prefiksem', r['mig3'] == ['saveTargets'] and r['afterMig3'] == [False, True, True]
              and r['keys'] == ['diktilo.feature.modes', 'diktilo.feature.saveTargets', 'diktilo.features.migrated.v1'], (r['mig3'], r['afterMig3'], r['keys']))
        check('features: localStorage rzuca -> zapas w pamieci', r['memFallback'])

        # component: toggle (lazy content, note), collapsible (aria-expanded)
        r = await pg.evaluate("""() => {
          const out = {}; let built = 0, toggled = [], changed = [];
          const g = UI.featureGate({ mode: 'toggle', title: 'Funkcja X', summary: 'Opis X', info: 'Info X', checked: false,
            onchange: v => changed.push(v), content: () => { built++; return UI.h('p', {id: 'g-content', text: 'Szczegoly X'}); } });
          document.body.appendChild(g);
          const sw = g.querySelector('[role=switch]'), body = g.querySelector('.feature-body'), note = g.querySelector('.feature-note');
          out.off = { built, hidden: body.hidden, checked: sw.getAttribute('aria-checked'), note: note.textContent, noteHidden: note.hidden, label: sw.getAttribute('aria-label'),
                      desc: (sw.getAttribute('aria-describedby') || '').split(' ').every(i => !!document.getElementById(i)), info: !!g.querySelector('.feature-info') };
          sw.click();
          out.on = { built, hidden: body.hidden, checked: sw.getAttribute('aria-checked'), noteHidden: note.hidden, changed: changed.slice() };
          sw.click(); sw.click();
          out.again = { built, changed: changed.slice(), hidden: body.hidden };
          g.setState(false); out.setState = [g.isOpen(), body.hidden, sw.getAttribute('aria-checked')];
          const g2 = UI.featureGate({ mode: 'toggle', title: 'Y', summary: 'S', checked: true, note: 'wlasna', content: () => { built += 10; return UI.h('i'); } });
          out.initiallyOn = [built, g2.querySelector('.feature-body').hidden];
          const g3 = UI.featureGate({ mode: 'toggle', title: 'Z', summary: 'S', checked: false, note: 'wlasna notka', content: () => UI.h('i') });
          out.customNote = g3.querySelector('.feature-note').textContent;
          let built2 = 0;
          const c = UI.featureGate({ mode: 'collapsible', title: 'Wyzwalacze', summary: 'Opis W', onToggle: v => toggled.push(v), content: () => { built2++; return UI.h('p', {text: 'tresc W'}); } });
          document.body.appendChild(c);
          const btn = c.querySelector('button.feature-toggle'), cb = c.querySelector('.feature-body'), cn = c.querySelector('.feature-note');
          out.c0 = { exp: btn.getAttribute('aria-expanded'), built2, hidden: cb.hidden, note: cn.textContent, controls: btn.getAttribute('aria-controls') === cb.id, sw: c.querySelectorAll('[role=switch]').length };
          btn.click(); out.c1 = { exp: btn.getAttribute('aria-expanded'), built2, hidden: cb.hidden, noteHidden: cn.hidden, toggled: toggled.slice() };
          btn.click(); out.c2 = { exp: btn.getAttribute('aria-expanded'), built2, hidden: cb.hidden, toggled: toggled.slice() };
          const c3 = UI.featureGate({ mode: 'collapsible', title: 'Otwarte', summary: 'S', expanded: true, content: UI.h('b', {text: 'od razu'}) });
          out.c3 = [c3.querySelector('button.feature-toggle').getAttribute('aria-expanded'), c3.querySelector('.feature-body b') !== null];
          g.remove(); c.remove(); return out; }""")
        check('featureGate toggle: wylaczony ukrywa tresc (nie buduje jej), notka stanu, aria',
              r['off']['built'] == 0 and r['off']['hidden'] and r['off']['checked'] == 'false' and r['off']['note'] == 'Wyłączone — ustawienia zachowane' and not r['off']['noteHidden']
              and r['off']['label'] == 'Funkcja X' and r['off']['desc'] and r['off']['info'], r['off'])
        check('featureGate toggle: wlaczenie odsłania i buduje tresc raz, onchange', r['on']['built'] == 1 and not r['on']['hidden'] and r['on']['checked'] == 'true' and r['on']['noteHidden']
              and r['on']['changed'] == [True] and r['again']['built'] == 1 and r['again']['changed'] == [True, False, True] and not r['again']['hidden'], (r['on'], r['again']))
        check('featureGate: setState/isOpen, poczatkowo wlaczony buduje od razu, wlasna notka', r['setState'] == [False, True, 'false'] and r['initiallyOn'] == [11, False] and r['customNote'] == 'wlasna notka', (r['setState'], r['initiallyOn']))
        check('featureGate collapsible: domyslnie zwiniety (aria-expanded=false, notka, tresc nie zbudowana)',
              r['c0']['exp'] == 'false' and r['c0']['built2'] == 0 and r['c0']['hidden'] and r['c0']['note'] == 'Aktywne — szczegóły zwinięte' and r['c0']['controls'] and r['c0']['sw'] == 0, r['c0'])
        check('featureGate collapsible: rozwiniecie i zwiniecie, tresc budowana raz, onToggle',
              r['c1']['exp'] == 'true' and r['c1']['built2'] == 1 and not r['c1']['hidden'] and r['c1']['noteHidden'] and r['c1']['toggled'] == [True]
              and r['c2']['exp'] == 'false' and r['c2']['built2'] == 1 and r['c2']['hidden'] and r['c2']['toggled'] == [True, False], (r['c1'], r['c2']))
        check('featureGate collapsible: expanded=true od razu', r['c3'] == ['true', True], r['c3'])
        check('featureGate: 0 bledow konsoli', pg.errs == [], pg.errs)

        # Modes screen: fresh profile + mock (6 modes, 3 targets) -> migration enables both features
        pg = await fresh(b, 'modes'); await pg.wait_for_selector('.mode-card')
        check('tryby: swiezy profil -> migracja wlacza Tryby i Cele zapisu', await pg.evaluate("[Features.isEnabled('modes'), Features.isEnabled('saveTargets'), localStorage.getItem('diktilo.features.migrated.v1')]") == [True, True, '1'])
        check('tryby: bramki pokazuja stan wlaczony', await pg.locator('#gate-modes').get_attribute('aria-checked') == 'true' and await pg.locator('#gate-targets').get_attribute('aria-checked') == 'true')
        # manual disabling of Save targets: the section disappears, data stays (PC-005)
        await pg.locator('#gate-targets').click(); await pg.wait_for_timeout(100)
        check('cele zapisu: wylaczone -> lista ukryta, notka, tryby nadal widoczne',
              not await pg.locator('ul.list').is_visible() and 'Wyłączone — ustawienia zachowane' in await pg.locator('.feature-note:visible').inner_text() and await pg.locator('.mode-card').count() == 6)
        check('cele zapisu: dane w pliku zostaja, flaga zapisana', await pg.evaluate("Bridge.listModes().then(f => f.targets.length)") == 3 and await pg.evaluate("localStorage.getItem('diktilo.feature.saveTargets')") == '0')
        await pg.locator('#gate-targets').click(); await pg.wait_for_timeout(100)
        check('cele zapisu: ponowne wlaczenie przywraca liste (3)', await pg.locator('ul.list > li').count() == 3)
        # disabling Modes: a card with a description and a switch, no list; the mode editor independent
        await pg.locator('#gate-modes').click(); await pg.wait_for_timeout(150)
        check('tryby: wylaczone -> brak kart i celow, karta z opisem i przelacznikiem',
              await pg.locator('.mode-card').count() == 0 and await pg.locator('#gate-targets').count() == 0 and 'skrót klawiszowy' in await pg.locator('.feature-summary').inner_text()
              and await pg.locator('#gate-modes').get_attribute('aria-checked') == 'false')
        check('tryby: wylaczone -> brak przycisku Nowy tryb, fokus wrocil na przelacznik, dane zostaja',
              await pg.get_by_role('button', name='Nowy tryb').count() == 0 and await pg.evaluate("document.activeElement.id") == 'gate-modes'
              and await pg.evaluate("Bridge.listModes().then(f => f.modes.length + ',' + f.targets.length)") == '6,3')
        await pg.locator('#gate-modes').click(); await pg.wait_for_selector('.mode-card'); await pg.wait_for_timeout(100)
        check('tryby: ponowne wlaczenie przywraca widok (6 kart, 3 cele)', await pg.locator('.mode-card').count() == 6 and await pg.locator('ul.list > li').count() == 3)
        # the mode editor works independently of the gates
        await pg.evaluate("Features.setEnabled('saveTargets', false)")
        await pg.locator('#edit-notatki').click(); await pg.wait_for_timeout(100)
        check('edytor trybu: dziala przy wylaczonych Celach zapisu (lista celow w selekcie)', await pg.get_by_label('Cel zapisu', exact=True).locator('option').count() >= 2)
        # fresh profile + a file with a single clean mode: both features stay disabled (default as macOS)
        pg2 = await fresh(b, 'start')
        await pg2.evaluate("""() => { Bridge.listModes = () => Promise.resolve({default_mode: 'wklej', modes: [{id: 'wklej', name: 'Wklej', icon: '📋', output: 'paste', enhance: true}], targets: []}); }""")
        await pg2.evaluate("App.show('modes', false)"); await pg2.wait_for_selector('#gate-modes'); await pg2.wait_for_timeout(100)
        check('tryby: czysta konfiguracja -> Tryby i Cele zapisu wylaczone, widoczna karta z przelacznikiem',
              await pg2.evaluate("[Features.isEnabled('modes'), Features.isEnabled('saveTargets')]") == [False, False] and await pg2.locator('#gate-modes').get_attribute('aria-checked') == 'false' and await pg2.locator('.mode-card').count() == 0)
        await pg2.locator('#gate-modes').click(); await pg2.wait_for_selector('.mode-card'); await pg2.wait_for_timeout(100)
        check('tryby: wlaczone recznie -> jeden tryb, Cele zapisu nadal wylaczone (notka)', await pg2.locator('.mode-card').count() == 1 and await pg2.locator('#gate-targets').get_attribute('aria-checked') == 'false'
              and await pg2.locator('ul.list').count() == 0)
        # keyboard navigation: the switch reachable with arrows/Tab and toggled with Space
        await pg2.locator('#gate-targets').focus(); await pg2.keyboard.press('Space'); await pg2.wait_for_timeout(100)
        check('bramka: Spacja przelacza (klawiatura/pad), lista celow sie odslania', await pg2.locator('#gate-targets').get_attribute('aria-checked') == 'true' and await pg2.locator('ul.list').is_visible())
        check('funkcje schowane (ekran Tryby): 0 bledow konsoli', pg.errs == [] and pg2.errs == [], (pg.errs, pg2.errs))

        # ---------- History: UI + performance ----------
        pg = await fresh(b, 'history'); await pg.wait_for_selector('.hrow')
        first_ms = await pg.evaluate("document.querySelector('.screen.hist').dataset.firstRenderMs")
        nodes = await pg.evaluate("document.querySelectorAll('.hist-spacer > *').length")
        check('historia: pierwszy render', int(first_ms) < 300, first_ms + ' ms')
        check('historia: wirtualizacja (malo wezlow DOM)', nodes < 60, nodes)
        check('historia: licznik 5000', '5000' in await pg.locator('.screen-header .chip').inner_text())
        # scrolling: frame measurement
        perf = await pg.evaluate("""async () => {
          const sc = document.querySelector('.hist-scroll'), frames = []; let last = performance.now(), run = true, maxNodes = 0;
          const tick = () => { const n = performance.now(); frames.push(n - last); last = n; maxNodes = Math.max(maxNodes, document.querySelectorAll('.hist-spacer > *').length); if (run) requestAnimationFrame(tick); };
          requestAnimationFrame(tick);
          const t0 = performance.now();
          for (let i = 0; i < 400; i++) { sc.scrollTop += 180; await new Promise(r => requestAnimationFrame(r)); }
          for (let i = 0; i < 200; i++) { sc.scrollTop -= 300; await new Promise(r => requestAnimationFrame(r)); }
          run = false; const total = performance.now() - t0; frames.sort((a, b) => a - b);
          return { total: Math.round(total), n: frames.length, p50: frames[Math.floor(frames.length * .5)], p95: frames[Math.floor(frames.length * .95)], max: frames[frames.length - 1], maxNodes, loaded: document.querySelectorAll('.hist-spacer').length ? 1 : 0, foot: document.querySelector('.hist-foot').textContent }; }""")
        print('PERF przewijanie 600 klatek:', json.dumps(perf))
        check('historia: przewijanie bez zacinan (p95 < 34 ms, max < 120 ms)', perf['p95'] < 34 and perf['max'] < 120, perf)
        check('historia: DOM nadal maly po przewijaniu', perf['maxNodes'] < 70, perf['maxNodes'])
        # loading through to the end
        await pg.evaluate("document.querySelector('.hist-scroll').scrollTop = 1e9"); 
        for _ in range(40):
            await pg.wait_for_timeout(100)
            if await pg.evaluate("document.querySelector('.hist-foot').textContent === ''"): break
            await pg.evaluate("document.querySelector('.hist-scroll').scrollTop = 1e9")
        check('historia: doczytanie wszystkich 5000 przy przewijaniu', await pg.evaluate("document.querySelector('.hist-foot').textContent === ''"), await pg.evaluate("document.querySelector('.hist-foot').textContent"))
        # keyboard
        await pg.evaluate("document.querySelector('.hist-scroll').scrollTop = 0"); await pg.wait_for_timeout(100)
        await pg.locator('.hrow').first.focus(); await pg.keyboard.press('ArrowDown'); await pg.keyboard.press('ArrowDown'); await pg.wait_for_timeout(100)
        check('historia: strzalki zmieniaja wybor (posinset 3)', await pg.evaluate("document.activeElement.getAttribute('aria-posinset')") == '3' and await pg.evaluate("document.activeElement.getAttribute('aria-selected')") == 'true')
        await pg.keyboard.press('End'); await pg.wait_for_timeout(300)
        check('historia: End -> ostatni wczytany wiersz', int(await pg.evaluate("document.activeElement.getAttribute('aria-posinset')")) >= 200)
        await pg.keyboard.press('Home'); await pg.wait_for_timeout(100)
        check('historia: Home -> pierwszy', await pg.evaluate("document.activeElement.getAttribute('aria-posinset')") == '1')
        # search
        t0 = await pg.evaluate("performance.now()")
        await pg.fill('#hist-search', 'ŻEBY ODPISAC'); await until(pg, "document.querySelector('.screen-header .chip').textContent.includes('Znaleziono')")
        dt = await pg.evaluate("performance.now()") - t0
        cnt = await pg.locator('.screen-header .chip').inner_text()
        check('historia: szukanie bez diakrytykow i wielkosci liter', 'Znaleziono' in cnt, cnt)
        print('PERF szukanie (z debounce 150 ms):', round(dt), 'ms')
        await pg.fill('#hist-search', 'zzzzqqxx'); await pg.wait_for_selector('.hist-empty:not([hidden])')
        check('historia: pusty wynik', 'Brak wyników' in await pg.locator('.hist-empty').inner_text())
        await pg.fill('#hist-search', ''); await pg.wait_for_selector('.hrow')
        # preview, copy, delete
        await pg.locator('.hrow').nth(1).click(); await pg.wait_for_timeout(100)
        txt = await pg.locator('.hist-text').inner_text(); await pg.get_by_role('radio', name='Surowy').click()
        check('podglad: surowy rozni sie od koncowego', (await pg.locator('.hist-text').inner_text()) != txt)
        # F8: UI.copy shows the toast only after clipboard.writeText is (re)solved (a microtask) —
        # the clipboard-write permission for the context + waiting for the element instead of an immediate check
        await pg.get_by_role('button', name='Kopiuj tekst').click()
        try: await pg.wait_for_selector('.toast', state='attached', timeout=5000); toast_ok = True
        except Exception: toast_ok = False
        check('kopiuj: toast', toast_ok)
        await pg.get_by_role('button', name='Usuń wpis').click(); await pg.get_by_role('button', name='Potwierdź usunięcie').click(); await pg.wait_for_timeout(300)
        check('usun: licznik 4999 (po dotychczasowym 5000)', '4999' in await pg.locator('.screen-header .chip').inner_text() or '4 999' in await pg.locator('.screen-header .chip').inner_text(), await pg.locator('.screen-header .chip').inner_text())
        check('historia: 0 bledow konsoli', pg.errs == [], pg.errs)
        # narrow screen: no horizontal scroll
        await pg.set_viewport_size({'width': 820, 'height': 700}); await pg.wait_for_timeout(200)
        check('waskie okno 820: brak poziomego scrolla', await pg.evaluate("document.documentElement.scrollWidth <= window.innerWidth"))
        for v in ['settings', 'modes', 'start']:
            await pg.goto(U + '#' + v); await pg.reload(); await pg.wait_for_timeout(400)
            check(f'{v} 1280x800/820: brak poziomego scrolla', await pg.evaluate("document.documentElement.scrollWidth <= window.innerWidth"))
        # bridge mapping -> Rust commands in Tauri mode (a window.__TAURI__ stub)
        ctx = await b.new_context(); pg = await ctx.new_page()
        await pg.add_init_script('''window.__calls = []; window.__TAURI__ = { core: { invoke: async (cmd, args) => { window.__calls.push([cmd, args]);
          if (cmd === 'get_config') return { speaches_url: 'http://a', model: 'm', llm_api_key: '***', speaches_api_key: null, hotkey: 'F9' };
          if (cmd === 'set_config') throw { kind: 'invalid', detail: [{ field: 'model', message: 'model nie może być pusty' }] };
          if (cmd === 'add_mode') return { default_mode: 'a', modes: [], targets: [] };
          if (cmd === 'remove_target') throw { kind: 'not_found', detail: 'cel zapisu x' };
          if (cmd === 'history_search') return { items: [], total: 7 };
          return null; } }, event: { listen: async () => () => {} } };''')
        await pg.goto(U + '#start'); await pg.wait_for_timeout(300)
        r = await pg.evaluate('''async () => { const o = {}; o.kind = Bridge.kind; o.caps = Bridge.caps;
          o.set = await Bridge.setConfig({ model: '' }); o.add = await Bridge.addMode({ id: 'a', name: 'A', output: 'paste', enhance: true });
          o.rm = await Bridge.removeTarget('x'); o.cnt = await Bridge.historyCount('abc'); o.list = await Bridge.historyList({ query: 'q', offset: 5, limit: 10 }); o.calls = window.__calls; return o; }''')
        calls = {c[0]: c[1] for c in r['calls']}
        check('tauri: kind/caps (brak reorder, paste, audio i clipboard)', r['kind'] == 'tauri' and r['caps'] == {'reorder': False, 'paste': False, 'audio': False, 'clipboard': False})
        rc = await pg.evaluate('''async () => { window.__calls.length = 0; const w = []; Object.defineProperty(navigator, 'clipboard', { value: { writeText: (t) => { w.push(t); return Promise.resolve(); } }, configurable: true });
          const ok = await Bridge.copyToClipboard('tekst uwagi').then(() => true, () => false);
          Object.defineProperty(navigator, 'clipboard', { value: { writeText: () => Promise.reject(new Error('odmowa')) }, configurable: true });
          const bad = await Bridge.copyToClipboard('x').then(() => true, () => false);
          return { ok, bad, w, cmds: window.__calls.map(c => c[0]) }; }''')
        check('tauri: copyToClipboard bez caps.clipboard = navigator.clipboard (bez komendy copy_to_clipboard), odmowa schowka = odrzucenie', rc['ok'] is True and rc['bad'] is False and rc['w'] == ['tekst uwagi'] and rc['cmds'] == [], rc)
        check('tauri: set_config dostaje caly config z kluczami ***', calls['set_config']['config'] == {'speaches_url': 'http://a', 'model': '', 'llm_api_key': '***', 'speaches_api_key': None, 'hotkey': 'F9'}, calls.get('set_config'))
        check('tauri: CommandError invalid -> {ok:false, errors}', r['set']['ok'] is False and r['set']['errors'][0]['field'] == 'model')
        check('tauri: add_mode {profile}, wynik ModesFile', calls['add_mode'] == {'profile': {'id': 'a', 'name': 'A', 'output': 'paste', 'enhance': True}} and r['add']['ok'] and r['add']['file']['default_mode'] == 'a')
        check('tauri: not_found -> komunikat', r['rm']['ok'] is False and r['rm']['message'] == 'cel zapisu x')
        check('tauri: historia z query -> history_search', calls['history_search'] == {'query': 'q', 'offset': 5, 'limit': 10} and r['cnt'] == 7)
        await ctx.close()
        # prefers-reduced-motion: no transitions
        ctx = await b.new_context(viewport={'width': 1280, 'height': 800}, reduced_motion='reduce'); pg = await ctx.new_page()
        await pg.goto(U + '#modes'); await pg.wait_for_selector('.mode-card')
        td = await pg.evaluate("[getComputedStyle(document.querySelector('.btn')).transitionDuration, getComputedStyle(document.querySelector('.switch')).transitionDuration]")
        check('reduced-motion: wylaczone przejscia przyciskow i przelacznikow', all(x.split(',')[0].strip() in ('0s', '0.001s') for x in td), td)
        await ctx.close()
        await service_tests(b)
        await shortcut_tests(b)
        await history_refresh_tests(b)
        await deck_tests(b)
        await dict_tests(b)
        await start_deck_tests(b)
        await pad_tests(b)
        await sciag_tests(b)
        await fidbek_tests(b)
        await tikety_tests(b)
        await b.close()

srv = serve()
asyncio.run(run())
srv.shutdown()
print('\nWYNIK:', 'OK' if not FAILS else 'PORAZKI: ' + '; '.join(FAILS))
sys.exit(1 if FAILS else 0)
