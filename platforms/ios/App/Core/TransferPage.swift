enum TransferPage {
    static let html = #"""
    <!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
    <title>AI 拼音 · 文件管理</title>
    <style>
    body{font:16px system-ui;background:#f1f5fa;color:#172941;margin:5vh auto;max-width:880px;padding:0 4%}
    main,dialog{background:white;border:0;border-radius:20px;padding:20px;box-shadow:0 8px 32px #1231}
    button,label{font:inherit;font-size:14px;cursor:pointer;color:#1262bd;border:0;border-radius:10px;padding:9px;background:#ebf4ff;margin:3px}
    #drop{border:2px dashed #afc9ed;border-radius:14px;text-align:center;padding:25px;margin:15px 0;color:#5c7492}
    article{display:flex;align-items:center;flex-wrap:wrap;padding:12px 0;border-top:1px solid #e9eef6}
    span{flex:1;min-width:140px;overflow-wrap:anywhere}small{color:#678;display:block}textarea{display:block;width:76vw;height:60vh;font:14px monospace}#status{color:#16559f}h3{overflow-wrap:anywhere}
    </style><h1>AI 拼音 · 文件管理</h1><main>
    <small>仅在可信网络中使用，保持手机停留在文件管理页面。文件可能包含密钥。</small>
    <h3 id="path"></h3><button id="back">上一级</button><button id="refresh">刷新</button><button id="newDir">新建文件夹</button>
    <div id="drop"><label>选择文件<input hidden type="file" multiple id="upload"></label> 或拖入文件（每个最多 32 MB）</div>
    <p id="status"></p><div id="list"></div></main>
    <dialog><h3 id="title"></h3><textarea spellcheck="false"></textarea><button id="save">保存 JSON</button><button id="cancel">取消</button></dialog>
    <script>
    const $=s=>document.querySelector(s), token=location.hash.slice(1), auth={Authorization:'Bearer '+token};
    let dir='', editing=''; const child=name=>dir?dir+'/'+name:name;
    async function api(op,path,body){const response=await fetch('/'+op+'?path='+encodeURIComponent(path),{headers:auth,method:body===undefined?'GET':'POST',body});if(!response.ok)throw Error(await response.text());return response}
    function run(fn){return async()=>{try{$('#status').textContent='';await fn()}catch(e){if($('dialog').open)alert(e.message);else $('#status').textContent=e.message}}}
    function button(row,text,fn){let b=document.createElement('button');b.textContent=text;b.onclick=run(fn);row.append(b)}
    async function show(path){let entries=await(await api('list',path)).json();dir=path;$('#path').textContent='AIPinyin/'+dir;$('#list').replaceChildren();
    for(let f of entries){const row=document.createElement('article'),info=document.createElement('span'),detail=document.createElement('small'),p=child(f.name);
    info.textContent=(f.directory?'📁 ':'')+f.name;detail.textContent=(f.directory?'':f.bytes.toLocaleString()+' B · ')+new Date(f.modified*1000).toLocaleString();info.append(detail);row.append(info);
    if(f.directory)button(row,'打开',()=>show(p));else{
    if(/\.json$/i.test(f.name))button(row,'查看 / 编辑',async()=>{let text=await(await api('text',p)).text();editing=p;$('#title').textContent=f.name;$('textarea').value=text;$('dialog').showModal()});
    button(row,'下载',async()=>{let a=document.createElement('a');a.href=URL.createObjectURL(await(await api('download',p)).blob());a.download=f.name;a.click();setTimeout(()=>URL.revokeObjectURL(a.href),30000)})}
    button(row,'删除',async()=>{if(confirm('永久删除 '+p+' 及全部内容？')){await api('delete',p,'');await show(dir)}});$('#list').append(row)}}
    $('#save').onclick=run(async()=>{const text=$('textarea').value;JSON.parse(text);await api('edit',editing,text);$('dialog').close();await show(dir)});
    $('#cancel').onclick=()=>$('dialog').close();$('#refresh').onclick=run(()=>show(dir));$('#back').onclick=run(()=>show(dir.split('/').slice(0,-1).join('/')));
    $('#newDir').onclick=run(async()=>{let name=prompt('新文件夹名称');if(name){await api('mkdir',child(name),'');await show(dir)}});
    function send(files){const items=Array.from(files);run(async()=>{for(let file of items){if(file.size>33554432)throw Error('文件超过 32 MB');await api('upload',child(file.name),file)}await show(dir);$('#status').textContent='上传完成'})()}
    $('#upload').onchange=e=>{send(e.target.files);e.target.value=''};$('#drop').ondragover=e=>e.preventDefault();$('#drop').ondrop=e=>{e.preventDefault();send(e.dataTransfer.files)};
    run(()=>show(''))();</script></html>
    """#
}
