"""Collect package metadata and original notices from the locked Cargo sources."""
import json, pathlib, subprocess, re, sys
out=pathlib.Path(sys.argv[1] if len(sys.argv)>1 else "dist/third-party")
out.mkdir(exist_ok=True,parents=True)
meta=json.loads(subprocess.check_output(["cargo","metadata","--offline","--locked","--format-version=1"]))
items=[]
for package in meta["packages"]:
 if not package["source"]:continue
 folder=pathlib.Path(package['manifest_path']).parent
 name=package['name']+"-"+package['version']
 files=[p for p in folder.iterdir() if p.is_file() and re.match(r"^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)",p.name,re.I)]
 for extra in ('LICENSES','licenses','LICENSE'):
  if (folder/extra).is_dir():files.extend(p for p in (folder/extra).rglob('*') if p.is_file())
 for f in files:
  dest=out/name/f.relative_to(folder)
  dest.parent.mkdir(parents=True,exist_ok=True)
  dest.write_bytes(f.read_bytes())
 items.append((name,package["license"] or package["license_file"],package["repository"] or "",len(files)))
 if not files:print("No separate file",name,package["license"])
(out/'DEPENDENCIES.tsv').write_text('Package\tDeclared license\tSource\tNotice files\n'+''.join('\t'.join(map(str,row))+'\n' for row in items))
print(len(items),'packages in the Cargo resolution, including build and optional dependencies')
