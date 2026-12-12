#!/usr/bin/env node
// Keyless npm guard (HAP-3507, shell-aware since HAP-3514). Every npm publish path must authenticate with npm trusted
// publishing (OIDC); no npm token exists any more. Fails when a workflow file:
//   1. mentions NPM_TOKEN (secret reference, workflow_call secret declaration, passed secret);
//   2. sets NODE_AUTH_TOKEN from a `${{ ... }}` expression, or writes an `_authToken` in any
//      form (`npm config set //host/:_authToken ...`, `echo ... >> .npmrc` / `~/.npmrc`), or writes `.npmrc` /
//      runs `npm config set` with text that assembles to `_auth` once quotes are removed (`'_auth''Token'`);
//   3. has a publish/dist-tag job (`npm publish`, `npm stage publish`, `npm dist-tag add|rm`,
//      `npx|npm exec ... npm@x publish|dist-tag`, also behind options such as `npm --loglevel info dist-tag add`,
//      a quoted subcommand, `bash -c`, `eval` or a heredoc) that
//      - lacks `id-token: write` (job level, else workflow level), or
//      - lacks `environment: release` (any other environment fails), or
//      - lacks, BEFORE its first publish/dist-tag step, an own step running
//        `npm install -g npm@<v>` with v >= 11.21.0 (11.x) or >= 12.2.0 (trusted publishing,
//        OIDC dist-tag) at command position (not inside `echo "..."`), not hidden in a comment and not soft-failed
//        (`|| true`, `if:`, `continue-on-error: true`), followed by an own step that really runs `npm --version` and
//        compares it with the pinned version (`test`, `[`, `[[` or `grep` holding the version);
//   4. calls publish-npm.yml from a job without `id-token: write`;
//   5. reads the registry (`npm view|show|info|v`, `npm dist-tag ls`) after a write without a real retry loop;
//   6. runs a command named by a shell variable (`N=npm; $N dist-tag add ...`): the lint cannot see what runs.
//   7. uses a marketplace action that publishes to npm itself (`JS-DevTools/npm-publish`, `changesets/action`, ...).
//
// Writes are also found behind `npx|npm exec -c`, `find -exec`, `source <(...)`, `node -e` strings (writes only), aliases and
// shell functions (called with their arguments); `bun|pnpm|yarn publish` count as writes.
//
// Shell text is tokenized (quotes, escapes, continuations, separators, substitutions, heredocs) rather than matched
// with regular expressions, so quoted text can neither hide nor fake a command.
//
// Usage: node scripts/release/lint-npm-keyless.mjs [workflows-dir]   (default .github/workflows)
import { readdirSync, readFileSync, realpathSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SOFT_FAIL_RE = /\|\|\s*(?:true\b|:(?=\s|$)|exit\s+0\b)|;\s*true\b|^\s*(?:-\s+)?if:|^\s*continue-on-error:\s*true/m;

// ---------------------------------------------------------------------------------------------------------------
// Shell tokenizer. Every rule below works on tokenized commands, never on raw lines, so quoting, escapes,
// continuations, separators inside quotes, substitutions, heredocs and `bash -c` / `eval` strings cannot hide or fake
// a command. Supported: single and double quotes, `$'...'`, backslash escapes and `\` continuations; `;` `&` `&&` `||`
// `|` and newlines as separators only outside quotes; `$( )`, backticks, `( )`, `<( )` recursed into; `${ }` and
// `$(( ))` kept as one word; redirects, heredocs and here-strings; function bodies flattened; `bash -c STRING`,
// `eval ARGS`, and heredoc / here-string / piped text fed to `bash`/`sh` re-parsed as scripts.
//
// A command is { words: [{ text, expands, subs }], redirs, heredocs, herestrings, nested, pipe }. `text` is the word
// with quotes and escapes removed; `expands` is true when the word holds a variable or command substitution outside
// single quotes; `pipe` is shared by the members of one pipeline. Commands come out in textual order, the commands of
// a substitution right after the command that holds it.
// ---------------------------------------------------------------------------------------------------------------
let pipeSeq = 0;
const newCmd = () => ({ words: [], redirs: [], heredocs: [], herestrings: [], nested: [], procsubs: [], pipe: 0 });
const PROCSUB = '/dev/fd/PROCSUB';
const WORD_END = new Set([' ', '\t', '\n', ';', '&', '|', '<', '>', ')']);
const REDIR_RE = /^(\d*)(<<<|<<-|<<|<>|<&|<|>>|>&|>\||>|&>>|&>)/;
const ANSI_ESC = { n: '\n', t: '\t', r: '\r', a: '\x07', b: '\b', e: '\x1b', E: '\x1b', f: '\f', v: '\v', '\\': '\\', "'": "'", '"': '"' };

// Index just after the `)` matching the `(` at `open`.
function afterMatchingParen(src, open) {
  let depth = 0;
  for (let j = open; j < src.length; j++) {
    if (src[j] === '(') depth++;
    else if (src[j] === ')' && --depth === 0) return j + 1;
  }
  return src.length;
}

// `$'...'`: returns [decoded text, index after the closing quote]; `i` is just after the opening quote.
function readAnsiC(src, i) {
  let text = '';
  while (i < src.length && src[i] !== "'") {
    if (src[i] !== '\\') { text += src[i++]; continue; }
    const m = src.slice(i + 1, i + 12).match(/^(?:x([0-9A-Fa-f]{1,2})|u([0-9A-Fa-f]{1,4})|U([0-9A-Fa-f]{1,8})|([0-7]{1,3}))/);
    if (m) {
      const code = m[1] ? parseInt(m[1], 16) : m[2] ? parseInt(m[2], 16) : m[3] ? parseInt(m[3], 16) : parseInt(m[4], 8);
      text += String.fromCodePoint(Math.min(code, 0x10ffff));
      i += 1 + m[0].length;
    } else {
      const next = src[i + 1] ?? '';
      text += ANSI_ESC[next] ?? next;
      i += 2;
    }
  }
  return [text, Math.min(i + 1, src.length)];
}

// Index just after the `}` closing a `${...}` whose body starts at `j`; substitutions inside are parsed into `st`.
function afterBrace(src, j, st) {
  let depth = 1;
  while (j < src.length) {
    const c = src[j];
    if (c === '\\') j += 2;
    else if (c === "'") { const e = src.indexOf("'", j + 1); j = e < 0 ? src.length : e + 1; }
    else if (c === '"') {
      j++;
      while (j < src.length && src[j] !== '"') {
        if (src[j] === '\\') j += 2;
        else if (src[j] === '$' && src[j + 1] === '(') j = dollarParen(src, j, st, true);
        else j++;
      }
      j++;
    } else if (c === '$' && src[j + 1] === '(') j = dollarParen(src, j, st, true);
    else if (c === '$' && src[j + 1] === '{') { depth++; j += 2; }
    else if (c === '}') { if (--depth === 0) return j + 1; j++; } else j++;
  }
  return src.length;
}

// `$(...)` or `$((...))` at `i`; returns the index after it. Appends the source to st.text, parsed commands to st.subs/st.sink.
function dollarParen(src, i, st, silent = false) {
  if (src[i + 2] === '(') {
    const end = afterMatchingParen(src, i + 1);
    if (!silent) st.text += src.slice(i, end);
    return end;
  }
  const r = parseList(src, i + 2, ')');
  st.subs.push(...r.cmds);
  st.sink.push(...r.cmds);
  if (!silent) { st.text += src.slice(i, r.end + 1); st.expands = true; }
  return r.end + 1;
}

// Handles the `$` at `i` (inside double quotes when `inDouble`); returns the next index.
function dollar(src, i, st, inDouble) {
  const c1 = src[i + 1];
  if (c1 === '(') return dollarParen(src, i, st);
  if (c1 === '{') {
    const end = afterBrace(src, i + 2, st);
    st.text += src.slice(i, end);
    st.expands = true;
    return end;
  }
  if (c1 === "'" && !inDouble) {
    const [text, end] = readAnsiC(src, i + 2);
    st.text += text;
    return end;
  }
  if (c1 === '"' && !inDouble) return i + 1; // locale string $"..."
  const name = src.slice(i + 1).match(/^[A-Za-z_][A-Za-z0-9_]*/);
  if (name) { st.text += '$' + name[0]; st.expands = true; return i + 1 + name[0].length; }
  if (c1 && /[@*#?$!\-0-9]/.test(c1)) { st.text += '$' + c1; st.expands = true; return i + 2; }
  st.text += '$';
  return i + 1;
}

function backtick(src, i, st) {
  let j = i + 1;
  while (j < src.length && src[j] !== '`') j += src[j] === '\\' ? 2 : 1;
  const cmds = parseScript(src.slice(i + 1, j).replace(/\\([`$\\])/g, '$1'));
  st.subs.push(...cmds);
  st.sink.push(...cmds);
  st.text += src.slice(i, j + 1);
  st.expands = true;
  return Math.min(j + 1, src.length);
}

// Reads one word starting at `i`; commands found in substitutions are pushed to `sink`. Returns [word, end].
function readWord(src, i, sink) {
  const st = { text: '', expands: false, subs: [], sink };
  const n = src.length;
  while (i < n) {
    const c = src[i];
    if (WORD_END.has(c)) break;
    if (c === '(') {
      if (!st.text.endsWith('=')) break; // `name=(a b)`: an array assignment stays one word
      const end = afterMatchingParen(src, i);
      st.text += src.slice(i, end);
      i = end;
    } else if (c === '\\') {
      if (src[i + 1] !== '\n') st.text += src[i + 1] ?? '';
      i += 2;
    } else if (c === "'") {
      const e = src.indexOf("'", i + 1);
      st.text += src.slice(i + 1, e < 0 ? n : e);
      i = e < 0 ? n : e + 1;
    } else if (c === '"') {
      i++;
      while (i < n && src[i] !== '"') {
        const d = src[i];
        if (d === '\\') {
          const next = src[i + 1] ?? '';
          if (next === '\n') { /* continuation */ } else if ('$`"\\'.includes(next)) st.text += next;
          else st.text += '\\' + next;
          i += 2;
        } else if (d === '$') i = dollar(src, i, st, true);
        else if (d === '`') i = backtick(src, i, st);
        else { st.text += d; i++; }
      }
      i++;
    } else if (c === '$') i = dollar(src, i, st, false);
    else if (c === '`') i = backtick(src, i, st);
    else { st.text += c; i++; }
  }
  return [{ text: st.text, expands: st.expands, subs: st.subs }, i];
}

// Parses commands from `start` until the unquoted `closer` (not consumed) or the end of `src`.
function parseList(src, start, closer) {
  const n = src.length;
  const cmds = [];
  let i = start;
  let cur = newCmd();
  let pipe = ++pipeSeq;
  const pending = [];
  const flush = (sep) => {
    if (cur.words.length || cur.redirs.length || cur.fnDef) { cur.pipe = pipe; cmds.push(cur); }
    cmds.push(...cur.nested);
    cur = newCmd();
    if (sep !== '|') pipe = ++pipeSeq;
  };
  while (i < n) {
    const c = src[i];
    if (closer && c === closer) break;
    if (c === ' ' || c === '\t' || c === '\r') { i++; continue; }
    if (c === '\\' && src[i + 1] === '\n') { i += 2; continue; }
    if (c === '#') { while (i < n && src[i] !== '\n') i++; continue; }
    if (c === '\n') {
      flush('nl');
      i++;
      for (const h of pending.splice(0)) {
        const lines = [];
        while (i < n) {
          let e = src.indexOf('\n', i);
          if (e < 0) e = n;
          const line = src.slice(i, e);
          i = Math.min(e + 1, n);
          if ((h.strip ? line.replace(/^\t+/, '') : line).replace(/\r$/, '') === h.delim) break;
          lines.push(line);
        }
        h.cmd.heredocs.push(lines.join('\n'));
      }
      continue;
    }
    if (c === ';') { flush('seq'); i += src[i + 1] === ';' ? 2 : 1; if (src[i - 1] === ';' && src[i] === '&') i++; continue; }
    if (c === '|') {
      if (src[i + 1] === '|') { flush('or'); i += 2; } else { flush('|'); i += src[i + 1] === '&' ? 2 : 1; }
      continue;
    }
    if (c === '&' && src[i + 1] !== '>') { flush('and'); i += src[i + 1] === '&' ? 2 : 1; continue; }
    if (c === ')') { flush('seq'); i++; continue; } // end of a `case` pattern
    if (c === '(') {
      if (src[i + 1] === '(') { // arithmetic command or `for ((...))` header: one word
        const end = afterMatchingParen(src, i);
        cur.words.push({ text: src.slice(i, end), expands: false, subs: [] });
        i = end;
      } else if (cur.words.length && /^\s*\)/.test(src.slice(i + 1))) { // function definition `name()`
        cur.fnDef = cur.words[cur.words.length - 1].text;
        cur.words = [];
        i = src.indexOf(')', i) + 1;
      } else {
        const r = parseList(src, i + 1, ')');
        cur.nested.push(...r.cmds);
        i = r.end + 1;
        flush('seq');
      }
      continue;
    }
    const digits = /^\d+(?=[<>])/.exec(src.slice(i, i + 12));
    if (digits || c === '<' || c === '>' || (c === '&' && src[i + 1] === '>')) {
      if ((c === '<' || c === '>') && src[i + 1] === '(') { // process substitution
        const r = parseList(src, i + 2, ')');
        cur.nested.push(...r.cmds);
        cur.procsubs.push(...r.cmds);
        cur.words.push({ text: PROCSUB, expands: false, subs: [] });
        i = r.end + 1;
        continue;
      }
      const m = REDIR_RE.exec(src.slice(i, i + 16));
      if (m) {
        i += m[0].length;
        while (src[i] === ' ' || src[i] === '\t') i++;
        const [target, end] = WORD_END.has(src[i] ?? ' ') ? [null, i] : readWord(src, i, cur.nested);
        i = end;
        cur.redirs.push({ op: m[2], fd: m[1], target });
        if (m[2] === '<<<' && target) cur.herestrings.push(target.text);
        else if ((m[2] === '<<' || m[2] === '<<-') && target) pending.push({ cmd: cur, delim: target.text, strip: m[2] === '<<-' });
        continue;
      }
    }
    const [word, end] = readWord(src, i, cur.nested);
    cur.words.push(word);
    i = end > i ? end : i + 1;
  }
  flush('end');
  return { cmds, end: i };
}

// The commands of a shell script, in order, plus those of every script hidden in them (`bash -c`, `eval`, heredocs,
// `find -exec`, `npx -c`, `node -e` strings), of every call to an alias or a function defined earlier in the script
// (a function body is run with the call's arguments in place of `$@` / `$1`).
export function parseScript(src) {
  return expandCmds(parseList(src, 0, null).cmds, { aliases: new Map(), funcs: new Map() }, new Set());
}

// The commands of the body of the function that `cmds[idx]` defines.
const opensGroup = (c) => c.words[0]?.text === '{' || (c.words[0]?.text === 'function' && c.words[2]?.text === '{');
function functionBody(cmds, idx) {
  let start = idx;
  if (!opensGroup(cmds[idx]) && !cmds[idx].nested.length && cmds[idx + 1] && opensGroup(cmds[idx + 1])) start = idx + 1; // `{` on the next line
  const def = cmds[start];
  if (!opensGroup(def)) return def.nested; // `name() ( ... )`
  const body = [];
  let open = 0;
  for (let j = start; j < cmds.length; j++) {
    if (opensGroup(cmds[j])) open++;
    else if (cmds[j].words[0]?.text === '}') open--;
    body.push(cmds[j]);
    if (open <= 0) break;
  }
  return body;
}
const functionName = (c, next) =>
  c.fnDef ?? (c.words[0]?.text === 'function' && (c.words[2]?.text === '{' || (c.words.length === 2 && next && opensGroup(next))) ? c.words[1].text : null);

// `cmd` as a call to a function with `args`: `$@`, `$*` and `$1`..`$9` take the call's words.
function instantiate(cmd, args) {
  const words = cmd.words.flatMap((w) => {
    if (w.text === '$@' || w.text === '$*') return args;
    const all = /^\$\{[@*](?::(\d+)(?::(\d+))?)?\}$/.exec(w.text); // ${@} ${*} ${@:2} ${@:1:2}
    if (all) {
      const from = Math.max(Number(all[1] ?? 1) - 1, 0);
      return args.slice(from, all[2] === undefined ? undefined : from + Number(all[2]));
    }
    const m = /^\$\{?(\d)(?::?[-=+?][^}]*)?\}?$/.exec(w.text); // $1 ${1} ${1:-default}
    if (m) {
      if (args[Number(m[1]) - 1]) return [args[Number(m[1]) - 1]];
      const fallback = /^\$\{\d:?-([^}]*)\}$/.exec(w.text);
      return fallback ? [{ ...w, text: fallback[1], expands: false, subs: [] }] : [];
    }
    if (/\$\{?\d/.test(w.text)) return [{ ...w, text: w.text.replace(/\$\{?(\d)\}?/g, (_, d) => args[Number(d) - 1]?.text ?? '') }];
    return [w];
  });
  return { ...cmd, words, eff: undefined, info: undefined };
}

function expandCmds(cmds, scope, active) {
  const out = [];
  cmds.forEach((original, idx) => {
    let c = original;
    let head = effective(c)[0]?.text;
    // An alias may name another alias: resolve to a fixed point (each alias once, so a cycle ends).
    for (const seen = new Set(); head && scope.aliases.has(head) && !seen.has(head) && seen.size < 16; ) {
      seen.add(head);
      c = { ...c, words: [...scope.aliases.get(head), ...effective(c).slice(1)], eff: undefined, info: undefined };
      head = effective(c)[0]?.text;
    }
    out.push(c);
    const fn = head && !active.has(head) ? scope.funcs.get(head) : null;
    if (fn) {
      // Only the commands the call's arguments change are new; the others already ran, in order, where the body stands.
      const text = (x) => x.words.map((w) => w.text).join('\0');
      const calls = fn.map((b) => [b, instantiate(b, effective(c).slice(1))]).filter(([b, i]) => text(b) !== text(i)).map(([, i]) => i);
      out.push(...expandCmds(calls, scope, new Set([...active, head])));
    }
    if (head === 'alias') {
      for (const a of argvText(effective(c).slice(1))) {
        const m = /^([^=]+)=([\s\S]*)$/.exec(a);
        const first = m && parseList(m[2], 0, null).cmds[0];
        if (first) scope.aliases.set(m[1], first.words);
      }
    }
    const name = functionName(original, cmds[idx + 1]);
    if (name) scope.funcs.set(name, functionBody(cmds, idx));
    const preds = c.pipe ? cmds.slice(0, idx).filter((p) => p.pipe === c.pipe) : [];
    for (const s of scriptsOf(c, preds)) {
      if (typeof s === 'string') out.push(...parseScript(s));
      else out.push(...parseScript(s.text).filter(isWriteCmd)); // a string inside `node -e` code: only writes count
    }
  });
  return out;
}

// ---- command position: assignments, keywords, wrappers --------------------------------------------------------
const KEYWORDS = new Set(['if', 'then', 'else', 'elif', 'do', '!', '{', '}', 'function', 'coproc']);
const WRAPPERS = {
  command: {}, builtin: {}, nohup: {}, setsid: {}, time: {}, exec: { val: ['-a'] }, nice: { val: ['-n'] },
  sudo: { val: ['-u', '-g', '-h', '-p', '-C', '-r', '-t', '-U', '-D', '-R', '-T'] },
  env: { val: ['-u', '-C', '-S', '-P'] },
  ionice: { val: ['-c', '-n', '-p', '-t'] },
  timeout: { val: ['-s', '-k', '--signal', '--kill-after'], positional: 1 },
  xargs: { val: ['-I', '-n', '-P', '-d', '-L', '-E', '-s', '-a', '-l', '--max-args', '--max-procs', '--delimiter', '--arg-file', '--replace'] },
  stdbuf: { val: ['-i', '-o', '-e'] }
};
const baseName = (t) => t.slice(t.lastIndexOf('/') + 1);
// A command's name as a tool is run on any OS: `C:/x/npm.cmd`, `npm.exe` and `NPM.CMD` are `npm`.
const toolName = (t) => baseName(t).replace(/\.(?:cmd|exe)$/i, '').toLowerCase();
const isAssignment = (w) => /^[A-Za-z_][A-Za-z0-9_]*\+?=/.test(w.text);

// The words that actually run: leading assignments, shell keywords and command wrappers (`env`, `sudo`, `command`,
// `timeout 5`, `xargs`, ...) removed. Empty for an assignment-only command or `command -v x`.
export function effectiveWords(words) {
  let i = 0;
  for (;;) {
    while (i < words.length && (KEYWORDS.has(words[i].text) || isAssignment(words[i]))) i += words[i].text === 'function' ? 2 : 1; // `function NAME`
    if (i >= words.length) return [];
    const base = baseName(words[i].text);
    const wrap = Object.hasOwn(WRAPPERS, base) ? WRAPPERS[base] : null;
    if (!wrap) return words.slice(i);
    i++;
    let positional = wrap.positional ?? 0;
    let lookup = false;
    while (i < words.length) {
      const t = words[i].text;
      if (isAssignment(words[i]) && base === 'env') { i++; continue; }
      if (t === '--') { i++; break; }
      if (t.startsWith('-') && t.length > 1) {
        if (base === 'command' && /^-[a-zA-Z]*[vV]/.test(t)) lookup = true;
        i += wrap.val && !t.includes('=') && wrap.val.includes(t) ? 2 : 1;
      } else if (positional > 0) { positional--; i++; } else break;
    }
    if (lookup) return [];
  }
}
export const effective = (cmd) => (cmd.eff ??= effectiveWords(cmd.words));
const argvText = (argv) => argv.map((w) => w.text);

// ---- scripts hidden in command arguments: bash -c, eval, heredocs and piped text fed to a shell -----------------
const SHELLS = new Set(['bash', 'sh', 'dash', 'zsh', 'ksh', 'ash']);
const shellQuote = (t) => (/^[\w@%+=:,./-]+$/.test(t) ? t : `'${t.replaceAll("'", "'\\''")}'`);
const JS_STRING_RE = /'((?:\\[\s\S]|[^'\\])*)'|"((?:\\[\s\S]|[^"\\])*)"|`((?:\\[\s\S]|[^`\\])*)`/g;
// The shell commands a piece of JavaScript may run: each string literal that holds a space, and, for every literal
// naming a package manager, that literal with the ones after it joined (`execFileSync('npm', ['publish'])`).
function jsCommandTexts(js) {
  const literals = [...js.matchAll(JS_STRING_RE)].map((m) => (m[1] ?? m[2] ?? m[3]).replace(/\\([\s\S])/g, '$1'));
  const argvForms = literals.flatMap((l, k) => (/^(?:.*\/)?(?:npm|npx|pnpm|yarn|bun)(?:\.cmd)?$/.test(l) ? [literals.slice(k).join(' ')] : []));
  return [...literals.filter((l) => /\s/.test(l)), ...argvForms];
}
// The `-c` / `--call` strings of `npx` and `npm exec` words (they run as a shell script).
function execScripts(words) {
  const scripts = [];
  for (let k = 0; k < words.length && words[k] !== '--'; k++) {
    const m = /^(?:-[A-Za-z]*c|--call)=([\s\S]*)$/.exec(words[k]);
    if (m) scripts.push(m[1]);
    else if (/^(?:-[A-Za-z]*c|--call)$/.test(words[k]) && k + 1 < words.length) scripts.push(words[++k]);
  }
  return scripts;
}
// The code strings of `node -e CODE`, `node --eval=CODE`, `node -p CODE`.
function evalCode(words) {
  const code = [];
  for (let k = 0; k < words.length; k++) {
    const m = /^--(?:eval|print)=([\s\S]*)$/.exec(words[k]);
    if (m) code.push(m[1]);
    else if (/^(?:--eval|--print|-[ep]{1,2})$/.test(words[k]) && k + 1 < words.length) code.push(words[++k]);
  }
  return code;
}
function scriptsOf(cmd, pipePredecessors) {
  const argv = effective(cmd);
  if (!argv.length) return [];
  const base = toolName(argv[0].text);
  const args = argvText(argv.slice(1));
  if (base === 'eval') return [args.join(' ')];
  // Text printed by `echo` / `printf` and the heredocs and here-strings of the commands that feed this one.
  const fed = (producers) => {
    const texts = [];
    for (const p of producers) {
      const pargv = effective(p);
      const pbase = pargv.length ? baseName(pargv[0].text) : '';
      if (pbase === 'echo' || pbase === 'printf') texts.push(argvText(pargv.slice(1)).join(' ').replaceAll('\\n', '\n'));
      texts.push(...p.heredocs, ...p.herestrings);
    }
    return texts;
  };
  const stdin = () => [...cmd.heredocs, ...cmd.herestrings, ...fed(pipePredecessors), ...fed(cmd.procsubs)];
  if (base === 'source' || base === '.') return args[0] === '/dev/stdin' || args[0] === PROCSUB ? stdin() : [];
  if (base === 'find') {
    const scripts = [];
    for (let k = 0; k < args.length; k++) {
      if (!/^-(?:exec|execdir|ok|okdir)$/.test(args[k])) continue;
      let end = k + 1;
      while (end < args.length && args[end] !== ';' && args[end] !== '+') end++;
      scripts.push(args.slice(k + 1, end).map(shellQuote).join(' '));
      k = end;
    }
    return scripts;
  }
  if (base === 'npx' || npmCall(argv)?.sub === 'exec') return execScripts(args);
  if (/^(?:node|nodejs|bun)$/.test(base)) return evalCode(args).flatMap((code) => jsCommandTexts(code).map((text) => ({ text })));
  if (!SHELLS.has(base)) return [];
  let k = 0;
  let cflag = false;
  let sflag = false;
  for (; k < args.length; k++) {
    const t = args[k];
    if (t === '--') { k++; break; }
    if (!/^[-+]./.test(t)) break;
    if (/^-[A-Za-z]*c[A-Za-z]*$/.test(t)) cflag = true;
    if (/^-[A-Za-z]*s[A-Za-z]*$/.test(t)) sflag = true;
    if (/^[-+][A-Za-z]*[oO]$/.test(t)) k++; // -o / -O take an option name
  }
  if (cflag) return k < args.length ? [args[k]] : [];
  if (k < args.length && args[k] !== '-' && !sflag) return args[k] === PROCSUB ? stdin() : []; // runs a script file
  return stdin();
}


// ---- npm argv resolution ------------------------------------------------------------------------------------------
// npm resolves a subcommand by alias and by unique prefix (`npm pub`, `npm vi`, `npm dist-tags`), so the subcommand
// is resolved the same way, from the unquoted token, after skipping options.
const NPM_COMMANDS = [
  'access', 'adduser', 'audit', 'bugs', 'cache', 'ci', 'completion', 'config', 'dedupe', 'deprecate', 'diff', 'dist-tag',
  'docs', 'doctor', 'edit', 'exec', 'explain', 'explore', 'find-dupes', 'fund', 'get', 'help', 'help-search', 'init',
  'install', 'install-ci-test', 'install-test', 'link', 'll', 'login', 'logout', 'ls', 'org', 'outdated', 'owner', 'pack',
  'ping', 'pkg', 'prefix', 'profile', 'prune', 'publish', 'query', 'rebuild', 'repo', 'restart', 'root', 'run', 'sbom',
  'search', 'set', 'shrinkwrap', 'stage', 'star', 'stars', 'start', 'stop', 'team', 'test', 'token', 'undeprecate',
  'uninstall', 'unpublish', 'unstar', 'update', 'version', 'view', 'whoami'
];
const NPM_ALIASES = {
  add: 'install', i: 'install', in: 'install', ins: 'install', inst: 'install', insta: 'install', instal: 'install',
  isnt: 'install', isnta: 'install', isntal: 'install', isntall: 'install', 'dist-tags': 'dist-tag', show: 'view',
  info: 'view', v: 'view', sh: 'view', rm: 'uninstall', r: 'uninstall', un: 'uninstall', unlink: 'uninstall',
  remove: 'uninstall', c: 'config', ddp: 'dedupe', la: 'ls', list: 'ls', ln: 'link', rb: 'rebuild', 'run-script': 'run',
  rum: 'run', urn: 'run', x: 'exec', up: 'update', upgrade: 'update', udpate: 'update', issues: 'bugs', home: 'docs',
  author: 'owner', s: 'search', se: 'search', find: 'search', t: 'test', tst: 'test', ic: 'ci', 'clean-install': 'ci',
  cit: 'install-ci-test', 'clean-install-test': 'install-ci-test', it: 'install-test'
};
const NPM_NAMES = [...NPM_COMMANDS, ...Object.keys(NPM_ALIASES)];
// Long and short npm options that take their value as the next word (`npm --loglevel info dist-tag add ...`).
const NPM_VALUE_OPTS = new Set([
  'loglevel', 'prefix', 'registry', 'userconfig', 'globalconfig', 'cache', 'workspace', 'w', 'tag', 'otp', 'access',
  'scope', 'before', 'omit', 'include', 'logs-dir', 'location', 'L', 'C', 'script-shell', 'node-options', 'cafile', 'ca',
  'proxy', 'https-proxy', 'message', 'm', 'auth-type', 'tag-version-prefix', 'save-prefix', 'fetch-retries',
  'fetch-timeout', 'init-module', 'package', 'p'
]);
const DIST_TAG_READS = new Set(['ls', 'list', 'l', 'sl']);

function npmCommand(word) {
  if (!word) return null;
  if (NPM_NAMES.includes(word)) return NPM_ALIASES[word] ?? word;
  const canon = new Set(NPM_NAMES.filter((n) => n.startsWith(word)).map((n) => NPM_ALIASES[n] ?? n));
  return canon.size === 1 ? [...canon][0] : null;
}

// The npm invocation `argv` (effective words) makes, or null. `sub` is the resolved subcommand (null when none),
// `rest` the words after it, `flags` every option word anywhere in the invocation.
function npmCall(argv) {
  if (!argv.length || toolName(argv[0].text) !== 'npm') return null;
  const words = argvText(argv.slice(1));
  const flags = words.filter((t) => t.startsWith('-'));
  let subAt = -1;
  for (let k = 0; k < words.length; k++) {
    const t = words[k];
    if (t === '--') continue;
    if (t.startsWith('-')) {
      if (!t.includes('=') && NPM_VALUE_OPTS.has(t.replace(/^-+/, ''))) k++;
      continue;
    }
    if (npmCommand(t)) { subAt = k; break; }
  }
  return { words, flags, sub: subAt < 0 ? null : npmCommand(words[subAt]), rest: subAt < 0 ? [] : words.slice(subAt + 1) };
}
const positionals = (words) => words.filter((t) => !t.startsWith('-'));

// True for `npm publish`, `npm stage publish|approve`, `npm dist-tag add|rm|...`, however the subcommand is quoted,
// abbreviated, or separated from `npm` by options. An exact `publish` / `dist-tag` word anywhere also counts, so an
// option whose value the option table does not know cannot hide the subcommand.
function npmWrites(call) {
  const writeWord = (words) => {
    for (let k = 0; k < words.length; k++) {
      if (words[k] === 'publish') return true;
      if (words[k] === 'stage' && words.slice(k + 1).some((t) => t === 'publish' || t === 'approve')) return true;
      if (words[k] === 'dist-tag' || words[k] === 'dist-tags') {
        const action = positionals(words.slice(k + 1))[0];
        if (action !== undefined && !DIST_TAG_READS.has(action)) return true;
      }
    }
    return false;
  };
  if (writeWord(call.words)) return true;
  if (call.sub === 'publish') return true;
  if (call.sub === 'stage') return call.rest.some((t) => npmCommand(t) === 'publish' || t === 'approve');
  if (call.sub === 'dist-tag') {
    const action = positionals(call.rest)[0];
    return action !== undefined && !DIST_TAG_READS.has(action);
  }
  return false;
}
// `npm view|show|info|v ...` or `npm dist-tag ls`: a registry read.
function npmReads(call) {
  if (call.sub === 'view') return true;
  return call.sub === 'dist-tag' && DIST_TAG_READS.has(positionals(call.rest)[0] ?? 'ls');
}

// `npx|npm exec|pnpm dlx ... npm@X ... publish|dist-tag`: a different npm than the pinned one. Returns npm@X's X.
function npxPublishVersion(argv, call) {
  const base = argv.length ? toolName(argv[0].text) : '';
  const words = argvText(argv.slice(1));
  if (!(base === 'npx' || (call && call.sub === 'exec') || (base === 'pnpm' && words.includes('dlx')))) return null;
  const at = words.findIndex((t) => /^(?:--package=|-p=)?npm@./.test(t));
  if (at < 0) return null;
  // `-c 'npm publish'` hands the publish to the shell as one word.
  const publishes = words.some((t) => t.split(/\s+/).some((x) => x === 'publish' || x === 'dist-tag' || x === 'dist-tags' || x === 'stage'));
  return publishes ? words[at].replace(/^(?:--package=|-p=)?npm@/, '') : null;
}

// `pnpm publish`, `bun publish`, `yarn publish`, `yarn npm publish`, `yarn npm tag add|rm`: another client publishing to npm.
function pnpmYarnPublish(argv) {
  const base = argv.length ? toolName(argv[0].text) : '';
  const words = argvText(argv.slice(1));
  if (base === 'pnpm' || base === 'bun') return words.includes('publish');
  if (base === 'yarn') {
    const at = words.indexOf('npm');
    if (at < 0) return words[0] === 'publish';
    return words[at + 1] === 'publish' || (words[at + 1] === 'tag' && (words[at + 2] === 'add' || words[at + 2] === 'remove' || words[at + 2] === 'rm'));
  }
  return false;
}

// The words a command runs, looking through a `while`/`until` header to its condition command.
function coreOf(cmd) {
  const e = effective(cmd);
  return e.length && (e[0].text === 'while' || e[0].text === 'until') ? effectiveWords(e.slice(1)) : e;
}
const infoOf = (cmd) => {
  if (cmd.info) return cmd.info;
  const argv = coreOf(cmd);
  const call = npmCall(argv);
  return (cmd.info = { argv, call, base: argv.length ? toolName(argv[0].text) : '' });
};
const isWriteCmd = (cmd) => {
  const { argv, call } = infoOf(cmd);
  return Boolean((call && npmWrites(call)) || pnpmYarnPublish(argv) || npxPublishVersion(argv, call) !== null);
};
const isReadCmd = (cmd) => {
  const { call } = infoOf(cmd);
  return Boolean(call && npmReads(call));
};
const isSleepCmd = (cmd) => infoOf(cmd).base === 'sleep';
const loopHead = (cmd) => effective(cmd)[0]?.text;
const isLoopOpen = (cmd) => /^(?:for|while|until)$/.test(loopHead(cmd) ?? '');
const isLoopClose = (cmd) => loopHead(cmd) === 'done';

// `npm install -g npm@X.Y.Z` at command position: the match [_, X, Y, Z], else null.
function npmPinOf(cmd) {
  const { call } = infoOf(cmd);
  if (!call || call.sub !== 'install' || !call.flags.some((f) => f === '-g' || f === '--global')) return null;
  // `--dry-run` and `--help` install nothing.
  if (call.flags.some((f) => /^--(?:dry-run|help)(?:=(?!false$|0$).*)?$/.test(f) || f === '-h' || f === '-?')) return null;
  return positionals(call.rest)[0]?.match(/^npm@(\d+)\.(\d+)\.(\d+)$/) ?? null;
}
// `npm --version` / `npm -v` as a real command.
function isNpmVersionCmd(cmd) {
  const { call } = infoOf(cmd);
  return Boolean(call && call.sub === null && call.flags.some((f) => f === '--version' || f === '-v'));
}
const COMPARATORS = new Set(['test', '[', '[[', 'grep', 'egrep', 'fgrep']);
// A step verifies the pin when a comparison command (`test`, `[`, `[[`, `grep`) holds the pinned version as one of its
// words AND compares the output of a real `npm --version`: through a substitution (`[ "$(npm --version)" = V ]`), a
// pipe (`npm --version | grep -qx V`), a variable assigned from one, or a file it was redirected to. Text inside
// `echo "npm --version 11.21.0"`, or a comparison next to an unrelated `npm --version`, proves nothing.
function verifiesVersion(cmds, version) {
  const versionCmds = cmds.filter(isNpmVersionCmd);
  if (!versionCmds.length) return false;
  const holdsVersionOutput = (w) => w.subs.some(isNpmVersionCmd);
  const variables = new Set();
  for (const c of cmds) {
    const first = effective(c)[0]?.text;
    const declares = c.words.length && (isAssignment(c.words[0]) || /^(?:export|local|declare|readonly|typeset)$/.test(first ?? ''));
    if (!declares) continue;
    for (const w of c.words) {
      const m = isAssignment(w) && /^([A-Za-z_][A-Za-z0-9_]*)\+?=/.exec(w.text);
      if (m && holdsVersionOutput(w)) variables.add(m[1]);
    }
  }
  const outputFiles = versionCmds.flatMap((c) => c.redirs.filter((r) => /^(?:>>?|>\||&>>?)$/.test(r.op) && r.target).map((r) => r.target.text));
  return cmds.some((c) => {
    const { argv, base } = infoOf(c);
    if (!COMPARATORS.has(base) || !argv.slice(1).some((w) => w.text.replaceAll('\\', '').includes(version))) return false;
    const operands = [...argv.slice(1), ...c.redirs.map((r) => r.target).filter(Boolean)];
    return (
      operands.some(holdsVersionOutput) ||
      operands.some((w) => [...variables].some((v) => new RegExp(`\\$(?:${v}\\b|\\{${v}[^}]*\\})`).test(w.text))) ||
      operands.some((w) => outputFiles.includes(w.text)) ||
      (c.pipe && versionCmds.some((v) => v.pipe === c.pipe))
    );
  });
}

// A number of tries a `for` header iterates: null when it is not a counted loop, NaN when the count is a variable.
function attemptsOf(argv) {
  if (argv[0]?.text !== 'for' || argv.length < 4 || argv[2].text !== 'in') return null;
  const list = argv.slice(3);
  if (list.length === 1) {
    const w = list[0];
    const seq = /^(?:\$\(|`)/.test(w.text) && w.subs.length ? effective(w.subs[0]) : [];
    if (seq.length && baseName(seq[0].text) === 'seq') {
      const nums = argvText(seq.slice(1)).map((x) => (/^-?\d+$/.test(x) ? Number(x) : NaN));
      if (!nums.length || nums.length > 3 || nums.some(Number.isNaN)) return NaN;
      const [first, step, last] = nums.length === 1 ? [1, 1, nums[0]] : nums.length === 2 ? [nums[0], 1, nums[1]] : nums;
      return step > 0 ? Math.max(0, Math.floor((last - first) / step) + 1) : NaN;
    }
    const range = w.text.match(/^\{(\d+)\.\.(\d+)\}$/);
    if (range) return Math.abs(Number(range[2]) - Number(range[1])) + 1;
  }
  return list.every((w) => /^\d+$/.test(w.text)) ? list.length : null;
}
// A loop is a real retry when it is a while/until, or a `for` over a count of MORE THAN ONE attempt, and it sleeps
// between tries. A loop that does one `npm view` per package, or one attempt, is not.
function isRetryLoop(cmd) {
  const argv = effective(cmd);
  if (/^(?:while|until)$/.test(argv[0].text)) return true;
  const n = attemptsOf(argv);
  return n !== null && (Number.isNaN(n) || n > 1);
}
const stepWrites = (cmds) => cmds.some(isWriteCmd);
// True when an npm registry read-back (`npm view|show|info|v`, `npm dist-tag ls`) after a write (earlier in this
// step, or `wrote` from an earlier step of the job) is not inside a retry loop (innermost loop is a counted/while/until
// loop that really runs `sleep`).
function badReadBack(cmds, wrote = false) {
  const stack = [];
  let bad = false;
  for (const c of cmds) {
    if (isLoopOpen(c)) stack.push({ retry: isRetryLoop(c), sleep: false, views: 0 });
    if (stack.length && isSleepCmd(c)) stack[stack.length - 1].sleep = true;
    if (wrote && isReadCmd(c)) {
      if (stack.length) stack[stack.length - 1].views++;
      else bad = true;
    }
    if (isWriteCmd(c)) wrote = true;
    if (isLoopClose(c) && stack.length) {
      const loop = stack.pop();
      if (loop.views && !(loop.retry && loop.sleep)) bad = true;
    }
  }
  return bad;
}

// An npm credential written through `.npmrc` (a redirect, `tee`, `cp`, ...) or `npm config set` whose assembled text
// (words with quotes removed, redirect targets, heredoc and here-string bodies, the rest of its pipeline) contains
// `_auth`: `'_auth''Token'` and `"_au"th` assemble to the same text a plain `_authToken` would.
function writesAuth(cmd, all) {
  const { argv, call, base } = infoOf(cmd);
  const npmrcRedirect = cmd.redirs.some((r) => /^(?:>>?|>\||&>>?)$/.test(r.op) && /npmrc/i.test(r.target?.text ?? ''));
  const npmrcTool = ['tee', 'cp', 'mv', 'sed', 'install', 'dd', 'ln', 'truncate'].includes(base) && argv.some((w) => /npmrc/i.test(w.text));
  const configSet = Boolean(call && (call.sub === 'set' || (call.sub === 'config' && /^s/.test(positionals(call.rest)[0] ?? ''))));
  if (!(npmrcRedirect || npmrcTool || configSet)) return false;
  const text = (x) => [...x.words.map((w) => w.text), ...x.redirs.map((r) => r.target?.text ?? ''), ...x.heredocs, ...x.herestrings].join('\n');
  const members = cmd.pipe ? all.filter((p) => p.pipe === cmd.pipe) : [cmd];
  return /_auth/i.test(members.map(text).join('\n'));
}

const indentOf = (line) => line.length - line.trimStart().length;
const isCommentOrBlank = (line) => /^\s*(#|$)/.test(line);

export function npmVersionOk(major, minor) {
  return (major === 11 && minor >= 21) || (major === 12 && minor >= 2) || major > 12;
}


// Steps of a job: blocks starting at `      - ` under the job's `steps:` key, without their `name:` lines.
function stepsOf(job) {
  const at = job.lines.findIndex((l) => /^ {4}steps:\s*$/.test(l));
  if (at < 0) return [];
  const steps = [];
  for (let j = at + 1; j < job.lines.length; j++) {
    const l = job.lines[j];
    if (/^ {6}-\s/.test(l)) steps.push([l]);
    else if (steps.length && !isCommentOrBlank(l)) steps[steps.length - 1].push(l);
  }
  return steps.map((lines) => lines.filter((l) => !/^\s*(-\s+)?name:/.test(l)).join('\n'));
}
const stripComments = (step) => step.split('\n').map((l) => l.replace(/\s#.*$/, '')).join('\n');
const softFails = (step) => SOFT_FAIL_RE.test(stripComments(step));

// The shell scripts of a step: the value of its `run:` key (block scalar, quoted or plain), then every other line's
// value on its own (`with: args: npm publish` still counts). `run` marks the real shell scripts.
function scriptsOfStep(step) {
  const lines = step.split('\n');
  const used = new Set();
  const scripts = [];
  for (let j = 0; j < lines.length; j++) {
    const m = lines[j].match(/^(\s*)(-\s+)?run:[ \t]*(.*)$/);
    if (!m || used.has(j)) continue;
    const keyIndent = m[1].length + (m[2] ? m[2].length : 0);
    used.add(j);
    const body = [];
    let k = j + 1;
    for (; k < lines.length && (lines[k].trim() === '' || indentOf(lines[k]) > keyIndent); k++) { body.push(lines[k]); used.add(k); }
    const nonBlank = body.filter((l) => l.trim() !== '');
    const block = m[3].match(/^([|>])[+-]?\d*[+-]?\s*(?:#.*)?$/);
    let text;
    if (block) {
      const dedent = Math.min(...nonBlank.map(indentOf));
      const dedented = body.map((l) => l.slice(Math.min(dedent, indentOf(l))));
      text = block[1] === '|' ? dedented.join('\n') : dedented.join('\n').replace(/([^\n])\n(?=[^\n])/g, '$1 ');
    } else {
      let first = m[3];
      const quoted = /^(["'])/.exec(first);
      if (!quoted) first = first.replace(/\s#.*$/, '');
      text = [first, ...nonBlank.map((l) => l.trim())].join('\n');
      if (quoted && text.length > 1 && text.endsWith(quoted[1])) {
        text = text.slice(1, -1);
        text = quoted[1] === "'" ? text.replaceAll("''", "'") : text.replace(/\\(["\\])/g, '$1').replaceAll('\\n', '\n');
      }
    }
    scripts.push({ text, run: true });
  }
  lines.forEach((l, j) => {
    if (used.has(j)) return;
    const value = l.replace(/^\s*(?:-\s+)?(?:[\w.-]+:\s*)?/, '');
    if (value) scripts.push({ text: value, run: false });
  });
  return scripts;
}
const GHA_EXPRESSION_RE = /\$\{\{[\s\S]*?\}\}/g;
// `${{ ... }}` is replaced by GitHub before the shell runs; the lint sees an opaque literal word.
const scriptCommands = (text) => parseScript(text.replace(GHA_EXPRESSION_RE, 'GHA_EXPR'));
// Every tokenized command of a step, in order, with the commands inside `bash -c`, `eval`, heredocs and substitutions.
export function commandsOf(step) {
  return scriptsOfStep(step).flatMap((s) => scriptCommands(s.text));
}
const runCommandsOf = (step) => scriptsOfStep(step).filter((s) => s.run).flatMap((s) => scriptCommands(s.text));
// Bourne-style shell steps only (bash, sh, dash, zsh, ksh, ash, also by path or behind `env`): a `pwsh` step's
// `$var = ...` is PowerShell, not a shell variable used as a command.
const isBashStep = (step) => {
  const m = step.match(/^\s*(?:-\s+)?shell:[ \t]*(.*)$/m);
  if (!m) return true;
  const words = m[1].replace(/\s#.*$/, '').replace(/["']/g, '').split(/\s+/).filter(Boolean);
  let k = 0;
  if (words[0] && toolName(words[0]) === 'env') {
    k = 1;
    while (k < words.length && (words[k].startsWith('-') || /^[A-Za-z_]\w*=/.test(words[k]))) {
      k += ['-u', '--unset', '-C', '--chdir'].includes(words[k]) ? 2 : 1; // these options take a value
    }
  }
  return !words.length || SHELLS.has(toolName(words[k] ?? ''));
};

function environmentOf(job) {
  const at = job.lines.findIndex((l) => /^ {4}environment:/.test(l));
  if (at < 0) return undefined;
  const inline = job.lines[at].replace(/^ {4}environment:\s*/, '').replace(/\s#.*$/, '').trim();
  if (inline) return inline.replace(/^['"]|['"]$/g, '');
  for (let j = at + 1; j < job.lines.length && (isCommentOrBlank(job.lines[j]) || indentOf(job.lines[j]) > 4); j++) {
    const m = job.lines[j].match(/^\s+name:\s*(\S+)/);
    if (m) return m[1].replace(/^['"]|['"]$/g, '');
  }
  return '';
}

// Splits a workflow into its top-level `permissions:` block and its jobs (indent-2 keys under `jobs:`).
function parseWorkflow(text) {
  const lines = text.split('\n');
  const top = { permissions: null };
  const jobs = [];
  let i = 0;
  const childBlock = (start, parentIndent) => {
    const body = [];
    let j = start + 1;
    for (; j < lines.length; j++) {
      if (isCommentOrBlank(lines[j])) { body.push(lines[j]); continue; }
      if (indentOf(lines[j]) <= parentIndent) break;
      body.push(lines[j]);
    }
    return { body, end: j };
  };
  const permissionsOf = (line, body) => {
    const inline = line.replace(/^\s*permissions:\s*/, '').trim();
    if (inline === 'write-all') return { writeAll: true, idToken: 'write' };
    const m = body.map((l) => l.match(/^\s*["']?id-token["']?:\s*["']?([A-Za-z-]+)["']?\s*(?:#.*)?$/)).find(Boolean);
    return { writeAll: false, idToken: m ? m[1] : undefined };
  };
  while (i < lines.length) {
    const line = lines[i];
    if (/^permissions:/.test(line)) {
      const { body, end } = childBlock(i, 0);
      top.permissions = permissionsOf(line, body);
      i = end;
      continue;
    }
    if (/^jobs:\s*$/.test(line)) {
      const { body, end } = childBlock(i, 0);
      let current = null;
      for (const l of body) {
        const m = l.match(/^ {2}([A-Za-z0-9_-]+):\s*$/);
        if (m) { current = { name: m[1], lines: [] }; jobs.push(current); continue; }
        if (current) current.lines.push(l);
      }
      i = end;
      continue;
    }
    i++;
  }
  for (const job of jobs) {
    const own = job.lines.findIndex((l) => /^ {4}permissions:/.test(l));
    job.permissions = null;
    if (own >= 0) {
      const body = [];
      for (let j = own + 1; j < job.lines.length; j++) {
        if (isCommentOrBlank(job.lines[j])) continue;
        if (indentOf(job.lines[j]) <= 4) break;
        body.push(job.lines[j]);
      }
      job.permissions = permissionsOf(job.lines[own], body);
    }
    job.hasEnvironment = job.lines.some((l) => /^ {4}environment:\s*\S/.test(l) || /^ {4}environment:\s*$/.test(l));
    job.uses = (job.lines.map((l) => l.match(/^ {4}uses:\s*(\S+)/)).find(Boolean) || [])[1];
  }
  return { top, jobs };
}


// Marketplace actions that run `npm publish` / `semantic-release` themselves, with an npm the guard cannot pin.
const NPM_PUBLISH_ACTIONS = /^(?:JS-DevTools\/npm-publish|mikeal\/merge-release|cycjimmy\/semantic-release-action|codfish\/semantic-release-action|changesets\/action|rxfork\/npm-publish|actions-js\/npm-publish)$/i;

export function lintWorkflow(name, text) {
  const errors = [];
  const code = text.split('\n').map((l) => (/^\s*#/.test(l) ? '' : l));
  code.forEach((line, n) => {
    if (/\bNPM_TOKEN\b/.test(line)) {
      errors.push(`${name}:${n + 1}: NPM_TOKEN is gone; npm publishes through trusted publishing (OIDC)`);
    }
    const action = line.match(/^\s*(?:-\s+)?uses:\s*['"]?([^\s'"@]+)/);
    if (action && NPM_PUBLISH_ACTIONS.test(action[1])) {
      errors.push(`${name}:${n + 1}: \`uses: ${action[1]}\` publishes to npm with its own npm; publish from a \`run:\` step with the pinned npm and trusted publishing (OIDC)`);
    }
    if (/NODE_AUTH_TOKEN['"]?\s*[:=].*\$\{\{/.test(line)) {
      errors.push(`${name}:${n + 1}: npm auth token set from an expression; use trusted publishing (OIDC)`);
    }
    if (/_authToken/.test(line)) {
      errors.push(`${name}:${n + 1}: _authToken written; use trusted publishing (OIDC), never an npm token`);
    }
  });

  const { top, jobs } = parseWorkflow(code.join('\n'));
  for (const job of jobs) {
    const perms = job.permissions || top.permissions;
    const idTokenWrite = Boolean(perms && perms.idToken === 'write');
    if (job.uses && /(^|\/)publish-npm\.yml$/.test(job.uses) && !idTokenWrite) {
      errors.push(`${name}: job ${job.name} calls publish-npm.yml without \`id-token: write\``);
    }
    const steps = stepsOf(job);
    const stepCmds = steps.map(commandsOf);
    steps.forEach((t, i) => {
      if (isBashStep(t)) {
        for (const c of runCommandsOf(t)) {
          const head = effective(c)[0];
          if (head && head.expands) {
            errors.push(`${name}: job ${job.name} runs a command named by a shell variable or substitution (\`${head.text}\`); the lint cannot see what it runs, so write the command out`);
          }
        }
      }
      for (const c of stepCmds[i]) {
        if (writesAuth(c, stepCmds[i])) {
          errors.push(`${name}: job ${job.name} writes an npm credential (\`_auth\`) through .npmrc or \`npm config set\`; use trusted publishing (OIDC), never an npm token`);
        }
      }
    });
    const publishAt = stepCmds.findIndex((cs) => cs.some(isWriteCmd));
    if (publishAt < 0) continue;
    steps.forEach((t, i) => {
      if (badReadBack(stepCmds[i], stepCmds.slice(0, i).some(stepWrites))) {
        errors.push(`${name}: job ${job.name} reads the registry with \`npm view\` right after an npm write without a retry (reads can be stale for seconds); wrap it in a counted \`for\`/\`while\`/\`until\` loop that sleeps between tries and fail only after the last try`);
      }
    });
    if (!idTokenWrite) errors.push(`${name}: job ${job.name} publishes to npm without \`id-token: write\``);
    const env = environmentOf(job);
    if (env === undefined) errors.push(`${name}: job ${job.name} publishes to npm without an \`environment:\``);
    else if (env !== 'release') errors.push(`${name}: job ${job.name} publishes to npm in environment '${env}', not 'release'`);
    // The last pin step before the first publish step is the npm that publishes.
    let pinAt = -1;
    let pin = null;
    for (let k = 0; k < publishAt; k++) {
      const m = stepCmds[k].map(npmPinOf).find(Boolean);
      if (m) { pinAt = k; pin = m; }
    }
    const pinned = pin ? `${pin[1]}.${pin[2]}.${pin[3]}` : null;
    for (const cs of stepCmds) {
      for (const c of cs) {
        const { argv, call } = infoOf(c);
        const version = npxPublishVersion(argv, call);
        if (version !== null && version !== pinned) {
          errors.push(`${name}: job ${job.name} publishes with \`npm@${version}\` through npx/npm exec, not the pinned npm ${pinned ?? '(none)'}`);
        }
      }
    }
    if (!pin || !npmVersionOk(Number(pin[1]), Number(pin[2])) || softFails(steps[pinAt])) {
      errors.push(
        `${name}: job ${job.name} needs its own step before the publish step running \`npm install -g npm@<version>\` ` +
          'with 11.21.0+ / 12.2.0+ (trusted publishing and OIDC dist-tag), without `|| true`, `if:` or `continue-on-error`'
      );
      continue;
    }
    const version = `${pin[1]}.${pin[2]}.${pin[3]}`;
    const verified = steps.slice(pinAt + 1, publishAt).some((t, k) => verifiesVersion(stepCmds[pinAt + 1 + k], version) && !softFails(t));
    if (!verified) {
      errors.push(`${name}: job ${job.name} needs a step after the npm pin and before publishing that runs \`npm --version\` and compares it with ${version}`);
    }
  }
  return errors;
}

export function lintWorkflowsDir(dir) {
  const files = readdirSync(dir).filter((f) => /\.ya?ml$/.test(f)).sort();
  return files.flatMap((f) => lintWorkflow(f, readFileSync(path.join(dir, f), 'utf8')));
}

export function isMainModule(argv1, moduleUrl) {
  if (!argv1) return false;
  try {
    return realpathSync(path.resolve(argv1)) === realpathSync(fileURLToPath(moduleUrl));
  } catch {
    return false;
  }
}

if (isMainModule(process.argv[1], import.meta.url)) {
  const dir = process.argv[2] || path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '.github', 'workflows');
  const errors = lintWorkflowsDir(dir);
  if (errors.length) {
    for (const e of errors) console.error(`::error::${e}`);
    process.exit(1);
  }
  console.log(`npm keyless lint: ${dir} ok`);
}
