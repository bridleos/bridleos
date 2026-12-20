// Run through browser_editor with Playwright on NODE_PATH.
const {chromium} = require('playwright');
const assert = require('node:assert/strict');

async function test() {
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM || '/usr/bin/chromium'});
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(5000);
    page.on('pageerror', error => console.error(error));
    const paired = process.argv[2] === 'paired';
    await page.goto(paired ? require('node:fs').readFileSync('opened', 'utf8') : process.env.SONGBOOK_URL);
    const editor = page.getByRole('textbox');
    const chart = page.getByRole('combobox');
    const preview = page.frameLocator('iframe');
    await preview.getByText('Morning', {exact:false}).waitFor();
    await editor.fill('[Em]Unsaved');
    await preview.getByText('Unsaved', {exact:false}).waitFor();
    const background = () => preview.locator('body').evaluate(el => getComputedStyle(el).backgroundColor);
    assert.equal(await background(), 'rgb(250, 250, 248)');
    if (process.argv[2] === 'bridge') {
      console.log('ready');
      await page.waitForFunction(() => document.querySelector('iframe').srcdoc.includes('#121216'), null, {timeout:95000});
      await preview.getByText('Unsaved').waitFor();
      assert.equal(await background(), 'rgb(18, 18, 22)');
      assert.equal(await editor.inputValue(), '[Em]Unsaved');
      await page.getByText(/Preview applied/).waitFor();
    }
    if (paired) {
      console.log('dirty');
      await new Promise(resolve => process.stdin.once('data', resolve));
      process.stdin.pause();
      assert.equal(await editor.inputValue(), '[Em]Unsaved');
    }
    await chart.selectOption('Dusk.txt');
    await preview.getByText('Night', {exact:false}).waitFor();
    assert.equal(await background(), 'rgb(250, 250, 248)');
    assert.equal(await editor.inputValue(), '[G]Night');
    await chart.selectOption('Dawn.txt');
    await page.reload();
    await preview.getByText('Unsaved', {exact:false}).waitFor();
    assert.equal(await background(), 'rgb(250, 250, 248)');
    assert.equal(await editor.inputValue(), '[Em]Unsaved');
    assert.equal(await preview.locator('.chord').innerText(), 'Em');
    await page.evaluate(() => {
      Storage.prototype.setItem = () => { throw new DOMException('Full', 'QuotaExceededError'); };
    });
    await editor.fill('[Am]Still working');
    await preview.getByText('Still working').waitFor();
    assert.match(await page.locator('output').innerText(), /storage full/i);
  } finally {
    await browser.close();
  }
}
test().catch(error => {console.error(error); process.exitCode = 1});
