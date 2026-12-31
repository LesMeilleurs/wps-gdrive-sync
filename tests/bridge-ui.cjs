const { JSDOM }=require('jsdom');
const fs=require("fs");
const dom=new JSDOM(fs.readFileSync('ui/index.html','utf-8'),{runScripts:"outside-only"});
const {window}=dom;
window.eval(`window.saved = [];window.__TAURI__={event:{listen: async()=>{}}, core:{invoke:async(cmd,data)=>{
    if (cmd==='get_app_info')return {platform:'windows',version:'2.2.0'};
    if (cmd==='get_config')return {syncEnabled:true,pairs:[{name:'first',id:'default',localWpsDir:'',gdriveSubfolder:'WPS Docs',enabled:true}],gdriveMode:'local_folder',gdriveLocalRoot:'',bulkDeleteGuardEnabled:true};
    if (cmd==='get_sync_state')return {status:'idle',progress:{},stats:{},network:{online:true},activities:[]};
    if(cmd==="pick_directory") return data.title.includes("Google") ? "/Drive" : "/Users/test/Sync Test"; if(cmd==="preview_bridge")return {files:2,bytes:500,skipped:1,target:"/Drive/WPS Docs/Sync Test"};
    if (cmd==='save_config'){window.saved.push(data.config);return data.config;}
    if (cmd==='check_for_updates')return {hasUpdate:false};
    }}};`);
window.HTMLDialogElement.prototype.showModal=function(){this.open=true};
window.HTMLDialogElement.prototype.close=function(){this.open=false};
window.eval(fs.readFileSync('ui/app.js','utf-8'));
const assert=require('node:assert/strict');
setImmediate(async()=>{
  const q=id=>window.document.getElementById(id);
  q("btnBridge").click();
  await q("bridgePick").onclick();
  await q("bridgeRootPick").onclick();
  await q("bridgePreview").onclick();
  console.log(q("bridgeReport").textContent);
  assert(q("bridgeSave").disabled);
  q("bridgeConsent").click();
  assert(!q("bridgeSave").disabled);
  q("bridgeDest").oninput();
  assert(q("bridgeSave").disabled);
  await q("bridgePreview").onclick();
  q("bridgeConsent").click();
  await q("bridgeSave").onclick();
  assert.equal(window.saved.length,1);
  assert.equal(window.saved[0].pairs.length,1);
  assert.equal(window.saved[0].pairs[0].syncMode,'wps_bridge');
  assert.equal(window.saved[0].pairs[0].gdriveSubfolder,'WPS Docs/Sync Test');
  assert(!q("bridge").open);
  console.log("PASS");dom.window.close();
});
