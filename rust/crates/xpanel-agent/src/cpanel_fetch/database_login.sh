# Keeps in `database_way` how root reaches the database server of this server, and in
# `database_password` the password that panel $1 holds of it, where the server does not let root in
# without one. It is given to a client by its environment alone, and never to a program that runs as
# another user.
database_way=(--protocol=socket) database_password=
database_login() {
    local client said
    # One line of the table CloudPanel prints.
    cell() { printf '%s\n' "$said" | sed -n "s/^| *$1 *| *\(.*[^ ]\) *|[[:space:]]*\$/\1/p" | head -n 1; }
    case $1 in virtualmin|cloudpanel) ;; *) return 0 ;; esac
    client=$(command -v mariadb || command -v mysql) || return 0
    ! "$client" --protocol=socket -e 'SELECT 1' </dev/null >/dev/null 2>&1 || return 0
    case $1 in
    virtualmin) database_password=$(sed -n 's/^pass=//p' "${under:-}/etc/webmin/mysql/config" 2>/dev/null | head -n 1) || : ;;
    # The panel stores it encrypted. The server it names is the one new databases go to, which can be
    # another machine; its root of this one signs in by the address alone, not by the socket.
    cloudpanel)
        said=$(clpctl db:show:master-credentials 2>/dev/null </dev/null) || return 0
        case "$(cell Host) $(cell 'User Name')" in '127.0.0.1 root'|'localhost root') ;; *) return 0 ;; esac
        database_password=$(cell Password)
        database_way=(--protocol=tcp --host=127.0.0.1 "--port=$(cell Port)")
        ;;
    esac
}
