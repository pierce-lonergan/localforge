// Code with one colour, set the way books set it: comments step back, the words of the language are stronger.
// A language that is not known here is shown as plain text. The text itself is never changed.

import { h } from "./dom.js";

const words = (text) => new Set(text.split(" "));
const C = "break case class const continue default do else enum for if return static struct switch typedef void while";
const slash = { note: "\\/\\/.*", block: true };
const hash = { note: "(?<=^|\\s)#.*" };

// `one` means that ' holds a single character, so that a lifetime such as 'a does not open a text.
const LANGUAGES = {
  rs: { ...slash, one: true, words: words("as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while") },
  js: { ...slash, words: words("async await break case catch class const continue default delete do else export extends false finally for from function if import in instanceof interface let new null of return static super switch this throw true try type typeof undefined var void while yield") },
  py: { ...hash, words: words("and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None nonlocal not or pass raise return True try while with yield") },
  go: { ...slash, one: true, words: words("break case chan const continue default defer else false for func go if import interface map nil package range return select struct switch true type var") },
  c: { ...slash, one: true, words: words(`${C} auto bool char delete double extern false float int long namespace new nullptr private protected public short signed sizeof template this true union unsigned using virtual`) },
  java: { ...slash, one: true, words: words(`${C} abstract as async await boolean bool byte catch char data double extends false final finally float foreach fun func get guard implements import in int interface internal is let long namespace new null nil object override package private protected public record sealed self set string super this throw throws true try using val var virtual when`) },
  sh: { ...hash, words: words("case do done elif else esac exit export fi for foreach function if in local param return then throw try while") },
  sql: { note: "--.*", block: true, words: words("add alter and as asc between by case create database default delete desc distinct drop else end exists foreign from group having in index insert into is join key left like limit not null on or order primary references returning right select set table then union unique update values view when where with") },
  lua: { note: "--.*", words: words("and break do else elseif end false for function if in local nil not or repeat return then true until while") },
  rb: { ...hash, words: words("begin break case class def do else elsif end ensure false for if in module next nil not or rescue return self super then true unless until when while yield") },
  conf: { ...hash, words: words("true false") },
  css: { block: true, words: new Set() },
};
const NAMES = {
  rust: "rs", javascript: "js", mjs: "js", cjs: "js", jsx: "js", ts: "js", tsx: "js", typescript: "js", python: "py", golang: "go", h: "c", cc: "c", cpp: "c", hpp: "c", cxx: "c", "c++": "c",
  cs: "java", "c#": "java", csharp: "java", kt: "java", kotlin: "java", swift: "java", scala: "java", dart: "java", bash: "sh", shell: "sh", zsh: "sh", ps1: "sh", powershell: "sh",
  ruby: "rb", toml: "conf", yaml: "conf", yml: "conf", ini: "conf", scss: "css",
};

function language(name) {
  const key = String(name ?? "").toLowerCase();
  const id = Object.hasOwn(NAMES, key) ? NAMES[key] : key;
  const l = Object.hasOwn(LANGUAGES, id) ? LANGUAGES[id] : null;
  if (l) l.parts ??= new RegExp([
    `"(?:[^"\\\\]|\\\\.)*"`, l.one ? `'(?:[^'\\\\]|\\\\.)'` : `'(?:[^'\\\\]|\\\\.)*'`, "`[^`]*`",
    `(${[l.block && "\\/\\*.*?(?:\\*\\/|$)", l.note].filter(Boolean).join("|")})`, "([A-Za-z_]\\w*)"].join("|"), "g");
  return l;
}
export const languageOf = (path) => /\.([\w+#]+)$/.exec(String(path ?? ""))?.[1] ?? "";

/** One list of nodes for each line. */
export function typeset(lines, name) {
  const l = language(name);
  if (!l) return lines.map((x) => [x]);
  let open = false; // a comment that goes on over several lines
  return lines.map((line) => {
    if (line.length > 1000) return [line];
    const out = [];
    let at = 0;
    if (open) {
      const end = line.indexOf("*/");
      if (end < 0) return [h("span.aside", null, line)];
      open = false;
      out.push(h("span.aside", null, line.slice(0, (at = end + 2))));
    }
    l.parts.lastIndex = at;
    for (let m; (m = l.parts.exec(line));) {
      const [all, note, word] = m;
      if (note ? false : !(word && l.words.has(l === LANGUAGES.sql ? word.toLowerCase() : word))) continue;
      if (m.index > at) out.push(line.slice(at, m.index));
      out.push(h(note ? "span.aside" : "span.word", null, all));
      at = m.index + all.length;
      if (note?.startsWith("/*") && !note.endsWith("*/")) open = true;
    }
    if (at < line.length) out.push(line.slice(at));
    return out;
  });
}
