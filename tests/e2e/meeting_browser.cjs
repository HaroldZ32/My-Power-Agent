// Called by meeting_clients.py with a temporary project and admin socket.
// No browser context sees the local admin connection or any other device's token.
const { chromium } = require('playwright')
const { strict: assert } = require('node:assert')
const { readFileSync } = require('node:fs')
const http = require('node:http')
const { url, card, socket } = JSON.parse(readFileSync(0, 'utf8'))

function local(path, payload) {
  return new Promise((resolve, reject) => {
    const request = http.request({ socketPath: socket, path: '/api/v1/' + path,
      method: 'POST', headers: { 'Content-Type': 'application/json' } }, response => {
      let result = ''
      response.on('data', chunk => { result += chunk })
      response.on('end', () => {
        const data = JSON.parse(result)
        if (!data.ok) reject(Error(data.error))
        else resolve(data)
      })
    })
    request.on('error', reject)
    request.end(JSON.stringify(payload))
  })
}
const conversation = body => local('conversation', { project: 'login', ...body })
const work = body => local('projects/login/work', {
  expected_instance: card.instance, meeting_id: card.meeting_id, ...body
})
const get = () => work({ action: 'meeting.get' })
const errors = []
const button = (page, name) => page.getByRole('button', { name, exact: true })
const open = async page => {
  await page.locator('#meetings button').first().click()
  await page.locator('#conference .question').waitFor()
}
const close = page => page.locator('#closeMeeting').click()

async function connect(browser, label, permissions, width) {
  const device = await conversation({ action: 'pair', label, permissions: ['read', ...permissions] })
  const page = await browser.newPage({ viewport: { width, height: 720 } })
  page.setDefaultTimeout(8000)
  page.on('pageerror', error => errors.push(error.message))
  await page.goto(url + '/desk')
  await page.fill('#project', 'login')
  await page.fill('#token', device.token)
  await page.click('#join')
  await page.getByText('实时连接', { exact: true }).waitFor()
  if (permissions.includes('meeting_read')) await page.locator('#meetings button').first().waitFor()
  assert.equal(await page.evaluate(() => document.body.scrollWidth <= innerWidth), true)
  return { page, id: device.device_id }
}

async function run(browser) {
  const caps = await conversation({ action: 'capabilities' })
  assert(caps.capabilities.includes('conversation.actions.v2'))
  await local('secretary', { action: 'access', project: 'login', enabled: true,
    instance: caps.instance, version: caps.policy_version })
  const legacy = await connect(browser, 'legacy', ['chat', 'confirm'], 375)
  assert.equal(await legacy.page.isVisible('#meetingPanel'), false)
  assert.doesNotMatch(await legacy.page.locator('#room').innerText(), /跨设备登录|锁定多久/)
  const viewer = await connect(browser, 'reviewer', ['meeting_read'], 960)
  if (!(await viewer.page.locator('#actions').evaluate(node => node.open))) {
    await viewer.page.locator('#actions summary').click()
  }
  await viewer.page.locator('#actionCheck').click()
  await viewer.page.locator('#actionResult').getByText(card.goal, { exact: false }).first().waitFor()
  const taskLink = viewer.page.locator('#actionResult').getByRole('button', { name: '查看会议 · 跨设备登录', exact: true })
  assert.equal(await taskLink.count(), 1, 'progress links to its meeting')
  await viewer.page.evaluate(() => loadMeetings(active))
  assert.equal(await taskLink.count(), 1, 'refresh never duplicates links')
  await taskLink.click()
  await viewer.page.locator('#conference .question').waitFor()
  await close(viewer.page)
  const search = viewer.page.locator('#meetingSearch')
  await search.fill('No matching minutes')
  await viewer.page.locator('#meetings button').waitFor({ state: 'hidden' })
  await search.fill('772')
  await viewer.page.locator('#meetings button').first().waitFor()
  await search.fill('Login rate limits')
  await viewer.page.locator('#meetings button').first().waitFor()
  await search.fill('')
  await open(viewer.page)
  assert.match(await viewer.page.locator('#conferencePin').innerText(), /login.*报到 0\/2/)
  assert.equal(await viewer.page.locator('#conference textarea,#conference .option').count(), 0)
  await viewer.page.locator('#conference summary').filter({ hasText: '讨论原文与纪要' }).click()
  await button(viewer.page, '加载原文').click()
  await viewer.page.locator('.material article').first().waitFor()
  await close(viewer.page)
  const speaker = await connect(browser, 'speaker', ['meeting_read', 'meeting_speak'], 390)
  const { page, id } = await connect(browser, 'owner', ['meeting_read', 'meeting_decide'], 320)
  await open(page)
  assert.equal(await button(page, '发言').count(), 0)
  await button(page, '选 B · 三十分钟').click()
  await button(page, '确认决定').waitFor()
  assert.equal((await get()).question.decision, null)
  await work({ action: 'meeting.amend', request_id: 'replace', question_id: card.question.question_id,
    revision: card.question.revision, question: '第五次失败后锁定多久？',
    options: ['十分钟', '三十分钟'], impact: '变更解锁测试' })
  await button(page, '重新核对').waitFor()
  assert.equal(await button(page, '确认决定').isDisabled(), true)
  await button(page, '重新核对').click()
  await page.getByText('第五次失败后锁定多久？', { exact: true }).first().waitFor()
  await open(speaker.page)
  assert.equal(await speaker.page.locator('#conference .option').count(), 0)
  await speaker.page.fill('#conference textarea', '按账号累计 <img src=x onerror=alert(1)>')
  await button(speaker.page, '发言').click()
  await button(speaker.page, '确认发送').click()
  await speaker.page.locator('#meetingNote').filter({ hasText: '回执 #' }).waitFor()
  await speaker.page.locator('#feed').getByText(/按账号累计/).first().waitFor({ state: 'attached' })
  assert.equal(await speaker.page.locator('#feed img').count(), 0)
  assert.equal((await get()).question.decision, null)
  await viewer.page.context().setOffline(true)
  // Force a real stream break, then reconnect with the saved message cursor.
  await viewer.page.evaluate(() => { active.abort.abort(); active.abort = new AbortController() })
  await viewer.page.getByText('重连中', { exact: true }).waitFor()
  await button(page, '选 B · 三十分钟').click()
  await button(page, '确认决定').click()
  await page.locator('#meetingNote').filter({ hasText: '回执 #' }).waitFor()
  const q = (await get()).question
  assert.equal(q.decision.selection, '三十分钟')
  assert.equal(q.decision.revision, 2)
  assert.equal(await page.evaluate(() => {
    const box = document.getElementById('conferenceBody')
    return box.scrollWidth <= box.clientWidth
  }), true)
  await viewer.page.context().setOffline(false)
  await viewer.page.getByText('实时连接', { exact: true }).waitFor()
  await viewer.page.locator('#feed').getByText('决定回执 · #' + q.decision.message_id).waitFor()
  assert.equal(await viewer.page.locator('#feed').getByText('决定回执 · #' + q.decision.message_id).count(), 1)
  await open(viewer.page)
  await viewer.page.locator('#conference').getByText('决定回执 #' + q.decision.message_id + ' · 三十分钟').waitFor()
  await conversation({ action: 'unpair', device_id: id })
  await page.waitForFunction(() => !document.querySelector('#token').value)
  assert.equal(await page.isVisible('#conference'), false)
  assert.equal(await page.locator('#meetings').innerText(), '')
  await work({ action: 'meeting.takeover', request_id: 'archive', meeting_revision: (await get()).revision,
    conclusion: '锁定三十分钟', basis: '用户决定', conditions: '跨设备累计' })
  await button(viewer.page, '重新核对').click()
  const receipt = viewer.page.locator('#conference .returnReceipt')
  await receipt.getByText(/决定人 @0/).waitFor()
  await receipt.getByText('实施条件 · 跨设备累计').waitFor()
  await receipt.getByText(/已解除本会等待.*人工暂停/).waitFor()
  const target = (await get()).return_receipt.targets.find(t => t.id === card.goal)
  assert.equal(target.released, true)
  assert.equal(target.claimable, false)
  assert.equal(target.blockers.includes('manual'), true)
  await viewer.page.locator('#feed .returnReceipt').getByText(/归档时.*来源 #/).waitFor()
  await viewer.page.locator('#conference summary').filter({ hasText: '讨论原文与纪要' }).click()
  await button(viewer.page, '查阅纪要').click()
  await viewer.page.locator('#conference').getByText('锁定三十分钟', { exact: true }).waitFor()
  await close(viewer.page)
  await viewer.page.locator('#meetings .returnReceipt').getByText(/已解除本会等待/).waitFor()
  await search.fill('跨设备累计')
  await viewer.page.locator('#meetings').getByText(/命中纪要 v/).waitFor()
  await search.fill('771')
  await viewer.page.locator('#meetings button').first().waitFor()
  assert.deepEqual(errors, [])
  console.log('Chromium', browser.version(), '320–960px, scoped history, stale decision, escaped comment, reconnect, receipt #' +
    q.decision.message_id + ', revocation and minutes OK')
}
;(async () => {
  const browser = await chromium.launch({ headless: true })
  try { await run(browser) } finally { await browser.close() }
})().catch(error => { console.error(error); process.exitCode = 1 })
