// What must hold for how any page looks, whatever it shows.

const { expect } = require('@playwright/test');

/** Nothing missing, unhandled or out of place. */
async function isSound(ui) {
  const { page } = ui;
  // A value that didn't make it into the markup.
  await expect(page.locator('#app')).not.toContainText(/undefined|NaN|\[object |Infinity/);
  const broken = await page.evaluate(() => {
    /* global H */
    const found = [];
    // Everything that looks clickable or editable does something.
    for (const kind of ['act', 'input', 'change', 'enter']) {
      for (const el of document.querySelectorAll(`#app [data-${kind}]`)) {
        const name = el.dataset[kind];
        if (name && typeof H[name] !== 'function') found.push(`nothing handles data-${kind}="${name}"`);
      }
    }
    // Everything on screen that can be clicked can be reached with Tab, and says what it is.
    for (const el of document.querySelectorAll('#app [data-act]:not([data-act=""]):not([data-act="stop"]):not([id^="modal-"]), #app a[href], #app button, #app input, #app select, #app textarea')) {
      if (el.closest('[inert]') || !el.checkVisibility()) continue;
      const what = `${el.tagName.toLowerCase()} ${el.dataset.act ?? el.id}`;
      if (el.tabIndex < 0) found.push(`Tab skips ${what}`);
      // The sliders are see-through on purpose, over a drawn one.
      if (!(el.type === 'range' ? el.parentElement : el).checkVisibility({ opacityProperty: true })) found.push(`Tab stops at ${what}, which is hidden`);
      const name = el.ariaLabel || el.title || el.placeholder || el.labels?.[0]?.textContent || el.textContent;
      if (!/[\p{L}\p{N}]/u.test(name)) found.push(`${what} "${name.trim()}" has no name`);
    }
    const main = document.getElementById('main-scroll');
    if (main && main.scrollWidth > main.clientWidth) found.push(`the page is ${main.scrollWidth - main.clientWidth}px too wide`);
    for (const el of document.querySelectorAll('#app *')) {
      const text = [...el.childNodes].filter((n) => n.nodeType === Node.TEXT_NODE).map((n) => n.data.trim()).join('');
      if (!text || !el.checkVisibility()) continue;
      const style = getComputedStyle(el);
      if (style.overflowX === 'visible' && style.display !== 'inline' && el.scrollWidth > el.clientWidth + 1) found.push(`"${text}" runs out of its box`);
      // Cut off after so many lines, but tall enough to show part of the next.
      const lines = Number(style.webkitLineClamp);
      if (lines && el.clientHeight > lines * parseFloat(style.lineHeight) + 2) found.push(`"${text}" shows more than ${lines} lines`);
    }
    return found;
  });
  expect(broken).toEqual([]);
}

/** Every text on screen stands out from what's behind it: 4.5 to 1, or 3 to 1 for large text. `within`: the widget has no #app. */
async function isReadable(ui, where, within = '#app') {
  const faint = await ui.page.evaluate((root) => {
    const pen = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
    const rgba = (color) => {
      pen.clearRect(0, 0, 1, 1);
      pen.fillStyle = color;
      pen.fillRect(0, 0, 1, 1);
      const [r, g, b, a] = pen.getImageData(0, 0, 1, 1).data;
      return [r, g, b, a / 255];
    };
    const over = ([r, g, b, a], under) => [r, g, b].map((c, i) => c * a + under[i] * (1 - a));
    const luminance = (rgb) => {
      const [r, g, b] = rgb.map((c) => c / 255).map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const found = new Set();
    for (const el of document.querySelectorAll(`${root} *`)) {
      const text = [...el.childNodes].filter((n) => n.nodeType === Node.TEXT_NODE).map((n) => n.data.trim()).join('');
      if (!text || !el.checkVisibility()) continue;
      const box = el.getBoundingClientRect();
      const behind = document.elementsFromPoint(box.x + box.width / 2, box.y + box.height / 2);
      if (!behind.includes(el)) continue; // scrolled away, or under a dialog
      const parents = [];
      for (let p = el; p; p = p.parentElement) parents.push(getComputedStyle(p));
      // Pictures, and what's faded out on purpose, have no one color to compare.
      const painted = parents.findIndex((p) => rgba(p.backgroundColor)[3] === 1);
      const near = painted < 0 ? parents : parents.slice(0, painted + 1);
      if (parents.some((p) => Number(p.opacity) < 1)) continue;
      // The page itself fades from the light at its top to its own color: text has to stand out from both.
      const drawn = near.findIndex((p) => p.backgroundImage !== 'none');
      if (drawn >= 0 && !near[drawn].backgroundImage.startsWith('radial-gradient(')) continue;
      const bases = drawn < 0 ? [getComputedStyle(document.documentElement).backgroundColor] : near[drawn].backgroundImage.match(/rgba?\([^)]*\)/g);
      const above = (drawn < 0 ? near : near.slice(0, drawn)).toReversed();
      const contrast = Math.min(...bases.map((base) => {
        const on = above.reduce((under, p) => over(rgba(p.backgroundColor), under), rgba(base).slice(0, 3));
        const [a, b] = [luminance(over(rgba(parents[0].color), on)), luminance(on)];
        return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      }));
      const px = parseFloat(parents[0].fontSize);
      const large = px >= 24 || (px >= 18.66 && Number(parents[0].fontWeight) >= 700);
      if (contrast < (large ? 3 : 4.5) - 0.05) found.add(`"${text}" ${contrast.toFixed(1)} to 1`);
    }
    return [...found];
  }, within);
  expect(faint, `hard to read ${where}`).toEqual([]);
}

module.exports = { isSound, isReadable };
