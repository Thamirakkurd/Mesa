// Lab: connects the pages to the engine over HTTP the way Android does with a port.
(function(){var ch=new MessageChannel(),q=[],busy=false;
function pump(){if(busy||!q.length)return;busy=true;fetch('/lab/frame',{method:'POST',body:q.shift()}).finally(function(){busy=false;pump()})}
ch.port2.onmessage=function(e){q.push(e.data);pump()};
window.__host=[];
function go(){window.postMessage('mesa-port','*',[ch.port1]);
fetch('/lab/frames').then(function(r){var rd=r.body.getReader(),buf=new Uint8Array(0);
(function next(){rd.read().then(function(x){if(x.done)return;var n=new Uint8Array(buf.length+x.value.length);n.set(buf);n.set(x.value,buf.length);buf=n;
for(;;){if(buf.length<4)break;var len=new DataView(buf.buffer,buf.byteOffset).getUint32(0,true);if(buf.length<4+len)break;var kind=buf[4],body=buf.slice(5,4+len);buf=buf.slice(4+len);
if(kind===0)ch.port2.postMessage(body.buffer);else window.__host.push(new TextDecoder().decode(body))}next()})})()})}
if(document.readyState==='complete')go();else window.addEventListener('load',function(){setTimeout(go,50)})})();
