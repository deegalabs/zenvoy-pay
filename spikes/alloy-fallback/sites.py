"""Groups the reports of a memcheck log by call stack, or by the innermost source file. Usage: sites.py log <stacks|files>"""
import re,sys
from collections import Counter
c=Counter()
L=open(sys.argv[1]).read().split('\n')
for i,l in enumerate(L):
    if 'Conditional jump' in l or 'Use of uninit' in l:
        kind='branch' if 'Cond' in l else 'use'
        f=[]
        for m in L[i+1:i+21]:
            g=re.search(r'0x\w+: (.*) \(([^()]*:\d+)\)$',m)
            if not g: break
            f.append(re.sub(r'<.*>','',g[1])[:34]+' '+g[2])
            if g[2].startswith('ct.rs:'): break
        c[kind+' | '+(' < '.join(f) if sys.argv[2]=='stacks' else re.sub(r':\d+$','',f[0].split()[-1]))]+=1
for k,v in c.most_common(): print(v,k)
