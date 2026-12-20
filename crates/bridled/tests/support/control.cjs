const {chromium} = require('playwright');
const assert = require('node:assert/strict');
const run = require('node:util').promisify(require('node:child_process').execFile);

async function test(phase) {
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM || '/usr/bin/chromium'});
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    await page.goto(process.env.SONGBOOK_URL);
    const source = page.getByRole('textbox');
    const stage = page.getByRole('button', {name:'Stage preview'});
    const chart = page.getByRole('combobox');
    const preview = page.frameLocator('iframe');
    const shown = text => preview.getByText(text).waitFor();
    const click = async text => {
      await stage.click();
      await page.waitForFunction(() => document.querySelector('iframe').srcdoc.includes('#121216'));
      await shown(text);
      assert.equal(await preview.locator('body').evaluate(el => getComputedStyle(el).backgroundColor), 'rgb(18, 18, 22)');
    };
    const tui = () => run('python3', ['tests/support/control.py', phase]);
    if (phase === 'install') {
      await shown('Morning');
      assert.equal(await stage.count(),0);
      await source.fill('[G]New morning');
      await shown('New morning');
      await tui();
      await stage.waitFor();
      assert.equal(await stage.count(),1);
      await click('New morning');
      // A chart switch during the typing debounce must keep the final edit.
      await source.fill('[G]Last morning');
      await chart.selectOption('Dusk.txt');
      await shown('Night');
      await source.fill('[A]New evening');
      await shown('New evening');
      await click('New evening');
    } else {
      await shown('New evening');
      assert.equal(await chart.inputValue(),'Dusk.txt');
      assert.equal(await stage.count(),1);
      await click('New evening');
      await chart.selectOption('Dawn.txt');
      await shown('Last morning');
      await click('Last morning');
      await tui();
      await stage.waitFor({state:'detached'});
      assert.equal(await source.inputValue(),'[G]Last morning');
      await chart.selectOption('Dusk.txt');
      await shown('New evening');
    }
  } finally {await browser.close();}
}
test(process.argv[2]).catch(error => {console.error(error); process.exitCode=1});
