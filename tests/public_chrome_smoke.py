import subprocess,json,signal,socket
from pathlib import Path
worker=str(Path(__file__).resolve().parent.parent/'assets/public_chrome_worker.mjs')
signal.alarm(35)
cmd=['/usr/bin/bwrap','--unshare-all','--die-with-parent','--new-session','--clearenv','--ro-bind','/usr','/usr','--symlink','usr/bin','/bin','--symlink','usr/lib','/lib','--symlink','usr/lib','/lib64','--proc','/proc','--dev','/dev','--tmpfs','/tmp','--dir','/home','--dir','/work','--setenv','PATH','/usr/bin','--setenv','HOME','/tmp','--setenv','XDG_RUNTIME_DIR','/tmp','--setenv','LC_ALL','C.UTF-8','--ro-bind',worker,'/work/worker.mjs','--chdir','/tmp','/usr/bin/node','/work/worker.mjs']
# A sentinel listens on the host loopback. The exact same network-isolated
# namespace must not be able to access it directly.
with socket.socket() as sentinel:
 sentinel.bind(("127.0.0.1",0)); sentinel.listen()
 port=sentinel.getsockname()[1]
 check=cmd[:cmd.index("/usr/bin/node")]+["/usr/bin/node","-e",
    f'const s=require("net").connect({port},"127.0.0.1");s.on("connect",()=>process.exit(9));s.on("error",()=>process.exit(0));setTimeout(()=>process.exit(0),2000)']
 assert subprocess.run(check,timeout=5,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL).returncode==0,"network namespace isolation failed"
p=subprocess.Popen(cmd,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
def send(m):p.stdin.write(json.dumps(m)+'\n');p.stdin.flush()
send({'type':'start','url':'https://example.com/jobs'})
seen=[]
try:
 for line in p.stdout:
  msg=json.loads(line)
  if msg['type']=='fetch':
   id=msg['id'];url=msg['url'];seen.append((url,msg['method'],msg['resource_type']))
   print('request',url,msg['method'],msg['resource_type'],flush=True)
   if url=='https://example.com/jobs':
    r={'type':'resource','id':id,'ok':True,'status':200,'headers':[{'name':'content-type','value':'text/html'}],'body':'<html><head><title>Public board</title></head><body><div id="jobs"></div><script src="/jobs/data.js"></script></body></html>'}
   elif url=='https://example.com/jobs/data.js':
    r={'type':'resource','id':id,'ok':True,'status':200,'headers':[{'name':'content-type','value':'text/javascript'}],'body':'document.querySelector("#jobs").textContent = "Rendered engineer vacancy"; fetch("https://127.0.0.1/private").catch(()=>{});'}
   else:r={'type':'resource','id':id,'ok':False}
   send(r)
  else:
   print('final',str(msg)[:700],flush=True)
   assert msg['type']=='result' and 'Rendered engineer vacancy' in msg['html']
   assert any(x[0]=='https://127.0.0.1/private' for x in seen)
   break
finally:
 p.kill(); p.wait()
