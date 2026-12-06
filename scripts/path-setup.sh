# Sourced by installers; $install_dir is an absolute path.
setup_insum_path() {
  case "$install_dir" in *:*|*'
'*) echo 'Installation path contains unsupported characters for shell configuration.' >&2; return 1;; esac
  shell=${SHELL:-}
  shell=${shell##*/}
  case "$shell" in
    zsh) config=${ZDOTDIR:-"$HOME"}/.zshenv ;;
    bash) config=$HOME/.bashrc ;;
    fish) config=${XDG_CONFIG_HOME:-"$HOME/.config"}/fish/config.fish ;;
    *) echo "Add $install_dir to PATH in your shell configuration."; return ;;
  esac
  mkdir -p "$(dirname "$config")"
  touch "$config"
  if [ "$shell" = fish ]; then
    escaped=$(printf '%s' "$install_dir" | sed "s/\\\\/\\\\\\\\/g; s/'/\\\\'/g")
    line="fish_add_path -- '$escaped'"
  else
    escaped=$(printf '%s' "$install_dir" | sed "s/'/'\\\\''/g")
    line="case \":\$PATH:\" in *:'$escaped':*) ;; *) export PATH='$escaped':\"\$PATH\" ;; esac"
  fi
  if ! grep -Fqx -- "$line" "$config"; then printf '\n%s\n' "$line" >> "$config"; fi
  if [ "$shell" = bash ]; then
    if [ -e "$HOME/.bash_profile" ]; then config=$HOME/.bash_profile
    elif [ -e "$HOME/.bash_login" ]; then config=$HOME/.bash_login
    elif [ -e "$HOME/.profile" ]; then config=$HOME/.profile
    else config=$HOME/.bash_profile; fi
    touch "$config"
    if ! grep -Fqx -- "$line" "$config"; then printf '\n%s\n' "$line" >> "$config"; fi
  fi
  printf 'PATH configured in %s. Open a new terminal or run this in the current session:\n%s\n' "$config" "$line"
}
