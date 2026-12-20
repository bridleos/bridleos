// The parent drives the PTY. Keep this page alive throughout each conversation.
const assert = require('node:assert/strict');
const {chromium} = require('playwright');
const lines = require('node:readline').createInterface({input:process.stdin});
const replies = lines[Symbol.asyncIterator]();
const pause = async step => {
  console.log(step);
  assert.equal((await replies.next()).value, step);
};

async function exercise(page, first) {
  page.setDefaultTimeout(8000);
  const chart = page.getByRole('combobox');
  const editor = page.getByRole('textbox');
  const stage = page.getByRole('button', {name:'Stage preview', exact:true});
  const preview = page.frameLocator('iframe');
  const methods = [];
  page.on('request', request => {
    if (request.url().endsWith('/api/rpc')) methods.push(request.postDataJSON().method);
  });
  const check = async (text, dark=false) => {
    if (dark) await page.waitForFunction(() => document.querySelector('iframe').srcdoc.includes('#121216'));
    const [, chord, words] = text.match(/^\[(.+?)\](.+)$/);
    await preview.getByText(words).waitFor();
    assert.equal(await editor.inputValue(), text);
    assert.equal(await preview.locator('.chord').innerText(), chord);
    assert.equal(await preview.locator('body').evaluate(el => getComputedStyle(el).backgroundColor),
                 dark ? 'rgb(18, 18, 22)' : 'rgb(250, 250, 248)');
  };
  const click = async text => {
    await check(text); // prove the light -> dark transition on this selection
    assert.equal(await stage.count(), 1);
    methods.length = 0;
    await stage.click();
    await check(text, true);
    assert.deepEqual(methods.filter(m => !['control.current', 'preview.pending'].includes(m)), ['song.preview']);
  };
  const dawn = '[Em]Private sunrise';
  const dusk = '[Am]Private twilight';
  await page.goto(require('node:fs').readFileSync('../opened', 'utf8').trim());
  if (first) {
    await check('[C]Morning');
    assert.equal(await stage.count(), 0);
    await editor.fill(dawn);
    await check(dawn);
    await pause('transient');
    await page.getByText(/Preview applied/).waitFor();
    await check(dawn, true);
    await page.reload();
    await check(dawn);
    await pause('review');
    assert.equal(await stage.count(), 0);
    await pause('apply');
    await stage.waitFor();
    await click(dawn);
    await chart.selectOption('Dusk.txt');
    await check('[G]Night');
    await editor.fill(dusk);
    await click(dusk);
  } else {
    await click(dusk);
    assert.equal(await chart.inputValue(), 'Dusk.txt');
    await chart.selectOption('Dawn.txt');
    await click(dawn);
    await pause('repeat');
    assert.equal(await stage.count(), 1);
    await pause('undo');
    await stage.waitFor({state:'detached'});
    assert.equal(await editor.inputValue(), dawn);
    await page.reload();
    await check(dawn);
    assert.equal(await stage.count(), 0);
    await chart.selectOption('Dusk.txt');
    await check(dusk);
  }
}

(async () => {
  const browser = await chromium.launch({executablePath:'/usr/bin/chromium'});
  try { await exercise(await browser.newPage(), process.argv[2] === 'first'); }
  finally { await browser.close(); }
})().catch(error => {console.error(error); process.exitCode = 1;}).finally(() => lines.close());
