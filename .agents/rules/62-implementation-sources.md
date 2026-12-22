# Implementation sources

arks behaves as git does and is an implementation of its own. This rule says what code may be written from. The Docker clean-room (rule `60-clean-room-verify`) is a place to test in and says nothing about this.

## May be used

- git's documentation: the manual pages, the format and protocol documents. Cite the page and summarize (rule `00-safety`).
- Published papers, standards and descriptions of an algorithm.
- Observed behaviour: runs of an installed git in a scratch directory, its output, exit status and files. Running git's own test suite against arks is an observation too: the number, the title and the output of a failing test may be used, the script itself is not opened. Find the case again with commands of your own.

## Must not

- Open the source code of git (its C files, scripts and tests), or a copy of it in another language, to write, repair or explain arks code.
- Copy or translate it, or take over its structure, order of steps, names of internal functions, or comments.
- Reproduce it from memory. When a step comes from what the author remembers of git's code, and no document or run shows it, stop and hand that part to somebody else.
- Take code from any other project without the owner's decision. Record its licence and keep its notice.

## Must

- Say in a comment or in the pull request where a rule that is not obvious comes from: the document, or the command that shows it.
- An author who has met git's source for a part does not write that part.
- Compare with git by behaviour. Tests are written for arks and state commands and results.

## Cite

- `.spec/sot/agent-governance.sot.md` item 18a
- `.spec/sot/git-compat-surface.sot.md`
- Rules `00-safety`, `60-clean-room-verify`
