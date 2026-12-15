# Only the package's persistent DSM volume may contain the archive.
volume_ready() {
    var=$(readlink -f "${SYNOPKG_PKGVAR:?}") || return 1
    volume=${var%/@appdata/OpenNVR}
    case "$volume" in /volume*) ;; *) return 1 ;; esac
    case "${volume#/volume}" in ''|*[!0-9]*) return 1 ;; esac
    [ "$var" = "$volume/@appdata/OpenNVR" ] || return 1
    awk -v vol="$volume" '$5 == vol {found=1} END {exit !found}' /proc/self/mountinfo || return 1
    [ -d "$var" ] && [ -w "$var" ] || return 1
    OPENNVR_DATA="$var/instance"
    [ ! -L "$OPENNVR_DATA" ]
}
