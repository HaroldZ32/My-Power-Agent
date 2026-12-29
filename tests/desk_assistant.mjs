// Structural tests of the paired assistant panel. No daemon, credentials,
// browser storage, network, or model needed. Run with node --test.
import { test } from 'node:test'
import { strict as assert } from 'node:assert'
import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'

const html=readFileSync(new URL('../src/desk.html',import.meta.url),'utf8')
const section=html.slice(html.indexOf('const assistantCapability='),html.indexOf('function quote(s,m)'))
function panel(){
  const elements={},requests=[]
  const el=id=>elements[id]??={value:'',textContent:'',reset(){},replaceChildren(){}}
  const active={instance:'i',project:'p',can:p=>['read','chat','model'].includes(p)}
  const response={status:'review',operation_id:'o',review_id:'review',request_id:'r',project:'p',instance:'i',
    policy_version:2,revision:1,recipient:{harness:'pi',model:'fixture'},share:'message',expires_ms:4102444800000}
  const controls=[]
  const node=(tag,text)=>{const item={tag,text};controls.push(item);return item}
  const api=async(_,req)=>{requests.push(req);return {...response}}
  const code=section+'\n;({assistStart,assistCall,leaveAssistant})'
  const ui=runInNewContext(code,{el,active,api,node,fetch:async(_,opts)=>{requests.push(JSON.parse(opts.body))},pretty:JSON.stringify,fail(){},window:{addEventListener(){}},uuid:()=> 'r'})
  const info={capabilities:['conversation.assist.v2'],project:'p',instance:'i',policy_version:2}
  return {ui,el,active,response,requests,info,controls}
}

test('existing chat or missing model permission cannot activate the assistant',async()=>{
  const {ui,el,active,requests,info}=panel()
  el('text').value='draft'
  ui.assistStart(active,{...info,capabilities:['conversation.v1']})
  assert.ok(el('assistCheck').disabled)
  active.can=p=>p!=='model'
  ui.assistStart(active,info)
  await ui.assistCall('assist.preview')
  assert.equal(requests.length,0)
  assert.equal(el('assistText').value,'')
})

test('one selection authorizes one scoped submission and receipt reads omit content',async()=>{
  const {ui,el,active,response,requests,info}=panel()
  ui.assistStart(active,info)
  el('text').value='draft'
  el('assistText').value='  opaque\n'
  await ui.assistCall('assist.preview')
  assert.equal(requests.length,0)
  el('assistShare').value='message'
  await ui.assistCall('assist.preview')
  assert.equal(requests[0].text,'  opaque\n')
  assert.equal(el('assistAllow').hidden,false)
  assert.match(el('assistResult').textContent,/fixture/)
  response.status='done'
  response.summary='opaque'
  await ui.assistCall('assist.submit')
  await ui.assistCall('assist.submit')
  await ui.assistCall('assist.receipt')
  assert.deepEqual(requests.map(r=>r.action),['assist.preview','assist.submit','assist.receipt'])
  assert.equal(requests[1].review_id,'review')
  assert.equal(requests[1].approve,true)
  assert.equal(requests[1].text,requests[0].text)
  assert.equal(el('text').value,'draft')
  assert.deepEqual(Object.keys(requests[2]).sort(),['action','expected_instance','expected_policy_version','request_id','requires'])
})

test('drift, ambiguous recipient and cancellation cannot approve a send',async()=>{
  for(const changed of [{instance:'other'},{share:'history'},{recipient:{harness:'pi'}},{}]){
    const {ui,el,active,response,requests,info}=panel()
    ui.assistStart(active,info)
    el('assistText').value='opaque'
    el('assistShare').value='message'
    Object.assign(response,changed)
    await ui.assistCall('assist.preview')
    response.status='cancelled'
    await ui.assistCall('assist.cancel')
    await ui.assistCall('assist.submit')
    assert.ok(el('assistAllow').hidden)
    assert.ok(requests.every(r=>!r.approve))
    if(!Object.keys(changed).length){
      assert.equal(requests[1].action,'assist.cancel')
      assert.equal(requests[1].text,undefined)
    }
  }
})

test('only a structured proposal with matching card can start a reviewed work request',async()=>{
  const {ui,el,active,response,requests,info,controls}=panel()
  active.policy=2
  active.can=()=>true
  ui.assistStart(active,info)
  const operation={kind:'create',outcome:'opaque',work_kind:'read_only'}
  const proposal={...response,request_id:'work-key',review_id:'work-review',operation_id:'work-op',
    requires_confirm:false,operation,card:{...operation,action:'create'}}
  Object.assign(response,{status:'done',summary:JSON.stringify(proposal),proposals:[]})
  el('assistKey').value='r'
  await ui.assistCall('assist.receipt')
  assert.equal(controls.length,0)
  response.proposals=[proposal,{...proposal,card:{...proposal.card,outcome:'other'}}]
  await ui.assistCall('assist.receipt')
  const buttons=controls.filter(n=>n.tag==='button')
  assert.equal(buttons.length,1)
  assert.ok(requests.every(r=>r.action==='assist.receipt'))
  response.request_id='work-key'
  await buttons[0].onclick()
  await buttons[0].onclick()
  assert.equal(requests.length,3)
  const work=requests[2]
  assert.equal(work.action,'work.submit')
  assert.equal(work.request_id,'work-key')
  assert.equal(work.review_id,'work-review')
  assert.equal(work.operation_id,'work-op')
  assert.equal(work.approve,undefined)
  assert.deepEqual(work.operation,operation)
})

test('generating receipts can be refreshed, cancelled or closed without resubmission',async()=>{
  for(const close of [false,true]){
    const {ui,el,active,response,requests,info}=panel()
    ui.assistStart(active,info)
    response.status='generating'
    el('assistKey').value='r'
    await ui.assistCall('assist.receipt')
    assert.equal(el('assistCancel').hidden,false)
    assert.equal(el('assistRead').disabled,false)
    assert.equal(el('assistCheck').disabled,true)
    el('assistKey').value='other'
    await ui.assistCall('assist.receipt')
    const refresh=ui.assistCall('assist.receipt')
    assert.equal(el('assistCancel').hidden,false)
    assert.equal(el('assistRead').disabled,true)
    response.status='cancelled'
    if(close)ui.leaveAssistant(active)
    else await ui.assistCall('assist.cancel')
    await refresh
    assert.deepEqual(requests.map(r=>r.action),['assist.receipt','assist.receipt','assist.receipt','assist.cancel'])
    assert.ok(requests.every(r=>r.request_id==='r'&&r.text===undefined))
    if(close)assert.equal(active.assistant,null)
    else assert.equal(active.assistant.state,'recorded')
  }
})

test('shared chat and follow-up never request a model or load the legacy proposal UI',()=>{
  assert.doesNotMatch(html,/id="model"|value="legacy"|id="ask"/)
  const section=html.slice(html.indexOf("el('compose').onsubmit="),html.indexOf("el('mode').onchange="))
  for(const reply of [undefined,'m']){
    const elements={compose:{},text:{value:'opaque'},mode:{value:'chat'}}
    const calls=[]
    runInNewContext(section,{active:{reply,can:()=>true},el:key=>elements[key],uuid:()=>'r',submit:(_,body)=>calls.push(body)})
    elements.compose.onsubmit({preventDefault(){}})
    assert.equal(calls[0].use_host,false)
    assert.equal(calls[0].action,reply?'follow_up':'chat')
  }
})

test('closing the assistant revokes the request, keeps the draft and clears sharing',async()=>{
  for(const race of [true,false]){
    const {ui,el,active,requests,info}=panel()
    ui.assistStart(active,info)
    el('assistant').open=true
    el('assistText').value='opaque'
    el('assistShare').value='history'
    const flight=ui.assistCall('assist.preview')
    if(!race)await flight
    el('assistant').open=false
    el('assistant').ontoggle()
    await flight
    await ui.assistCall('assist.submit')
    assert.equal(active.assistant,null)
    assert.equal(el('assistant').hidden,false)
    assert.equal(el('assistText').value,'opaque')
    assert.equal(el('assistShare').value,'')
    assert.ok(el('assistAllow').hidden)
    assert.equal(requests.length,race?3:2)
    assert.ok(requests.slice(1).every(r=>r.action==='assist.cancel'&&r.request_id==='r'&&!r.text))
  }
})

test('closing during receipt lookup revokes only a matching live operation',async()=>{
  for(const [status,instance,expected] of [['generating','i',true],['generating','other',false],['done','i',false]]){
    const {ui,el,active,requests,info,response}=panel()
    ui.assistStart(active,info)
    el('assistant').open=true
    el('assistKey').value='r'
    Object.assign(response,{status,instance})
    const flight=ui.assistCall('assist.receipt')
    el('assistant').open=false
    el('assistant').ontoggle()
    assert.equal(requests.length,1)
    await flight
    assert.equal(requests.length,expected?2:1)
    if(expected){
      assert.equal(requests[1].action,'assist.cancel')
      assert.equal(requests[1].request_id,'r')
    }
  }
})
