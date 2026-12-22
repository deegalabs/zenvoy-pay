"""Groups the reports of a memcheck log by source line. Usage: sites.py log"""
import re,sys
from collections import Counter
c=Counter()
L=open(sys.argv[1]).read().split('\n')
for i,l in enumerate(L):
    if 'Conditional jump' in l or 'Use of uninit' in l:
        kind='branch' if 'Cond' in l else 'use'
        f=[]
        for m in L[i+1:i+7]:
            g=re.search(r'0x\w+: (.*) \(([^()]*:\d+)\)$',m)
            if g: f.append(re.sub(r'<.*>','',g[1])[:34]+' '+g[2])
        c[kind+' | '+' < '.join(f[:4])]+=1
for k,v in c.most_common(int(sys.argv[2]) if len(sys.argv) > 2 else None): print(v,k)
