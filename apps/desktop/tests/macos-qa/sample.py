import subprocess,re,time,json,os,sys
p=sys.argv[1];o=sys.argv[2];duration=int(sys.argv[3]) if len(sys.argv)>3 else 170
with open(o,'w') as f:
 start=time.time()
 while time.time()-start<duration:
  t=time.time();s=open(p).read() if os.path.isfile(p) else '';beg=re.findall(r'AB_BEGIN ([^ ]+)',s);end=re.findall(r'AB_RESULT ([^ ]+)',s);label=beg[-1] if beg and (not end or end[-1]!=beg[-1]) else 'idle'
  if 'AB COMPLETE' in s or 'test result: FAILED' in s:break
  raw=subprocess.check_output(['ps','-axo','pid,ppid,%cpu,comm'],text=True);rows=[]
  for line in raw.splitlines()[1:]:
   a=line.strip().split(None,3)
   if len(a)==4:rows.append((int(a[0]),int(a[1]),float(a[2]),a[3]))
  tests=[q[0] for q in rows if 'gdesk_desktop-' in q[3]]
  ff=sum(q[2] for q in rows if q[1] in tests and 'ffmpeg' in q[3].lower());official=[q[0] for q in rows if q[3].endswith('/GDesk.app/Contents/MacOS/GDesk')];others=[q for q in rows if q[1] in official and 'ffmpeg' in q[3].lower()]
  gd=sum(q[2] for q in rows if q[0] in tests); ws=sum(q[2] for q in rows if q[3].endswith('/WindowServer'))
  gpu=subprocess.check_output(['ioreg','-r','-c','AGXAccelerator','-d','1','-w','0'],text=True);vals=[int(x) for x in re.findall(r'"Device Utilization %"=([0-9]+)',gpu)]
  f.write(json.dumps(dict(ts=t,label=label,ffmpeg=ff,gdesk=gd,windowserver=ws,gpu=max(vals or [0]),other_streams=len(others),other_cpu=sum(q[2] for q in others)))+'\n');f.flush();time.sleep(max(0,1-(time.time()-t)))
