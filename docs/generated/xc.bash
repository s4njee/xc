# Generated from docs/help-source.toml; do not edit.
_xc() {
  local cur="${COMP_WORDS[COMP_CWORD]}"
  local jobs="pack list check unpack -x cat"
  COMPREPLY=( $(compgen -W "$jobs" -- "$cur") )
}
complete -F _xc xc

# Job descriptions (used by completion front ends and package tooling):
#   pack: Pack a folder
#   list: See what is inside
#   check: Check an archive
#   unpack: Restore safely
#   member: Restore one selected member
#   cat: Read one file member
