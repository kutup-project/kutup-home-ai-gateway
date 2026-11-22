// Prints the licence notices of the admin UI's production dependencies (fonts included).
// Input (stdin): the output of `pnpm licenses list --prod --json`, run in web/.
// Used by scripts/third-party-licenses.sh.
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'

const byLicense = JSON.parse(readFileSync(0, 'utf8'))
const packages = Object.values(byLicense)
  .flat()
  .sort((a, b) => a.name.localeCompare(b.name))

const LICENSE_FILE = /^(licen[sc]e|copying|notice)([.-].*)?$/i

function texts(dir) {
  // a missing directory means the dependencies are not installed: fail rather than
  // write a file without the licence texts
  const names = readdirSync(dir)
  return names
    .filter((n) => LICENSE_FILE.test(n))
    .sort()
    .map((n) => readFileSync(join(dir, n), 'utf8').replace(/\r\n/g, '\n').trim())
}

const MIT = `Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`

// A package without a licence file: what its package.json declares, with the licence's
// standard text where that is known.
function declared(p) {
  const note = `(The package ships no licence file; its package.json declares the licence ${p.license}.)`
  if (p.license !== 'MIT') return note
  return `${note}\n\nMIT License\n\nCopyright (c) ${p.author || `the ${p.name} authors`}\n\n${MIT}`
}

const missing = []
const out = []
for (const p of packages) {
  const found = [...new Set(p.paths.flatMap(texts))]
  if (found.length === 0) missing.push(`${p.name} (${p.license})`)
  out.push('-'.repeat(78))
  out.push(`${p.name} ${p.versions.join(', ')}`)
  out.push(`Licence: ${p.license}`)
  if (p.homepage) out.push(`Homepage: ${p.homepage}`)
  out.push('')
  out.push(found.length ? found.join('\n\n') : declared(p))
  out.push('')
}
process.stdout.write(out.join('\n') + '\n')
if (missing.length) {
  process.stderr.write(`no licence file in: ${missing.join(', ')}\n`)
}
