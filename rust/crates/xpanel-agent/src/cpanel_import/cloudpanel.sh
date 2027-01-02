# What CloudPanel's own database says, one row a line: `record`, its table and the row as JSON with TAB
# between them, `record TAB end` last. It comes before the answer of `generic.sh` and takes the same
# arguments. The database is opened to be read alone, and no password of it is taken. CloudPanel holds
# it while it writes, for longer on a busy disk. `record TAB failed` says why it was not read.
cloudpanel() (
set -uo pipefail
export LC_ALL=C PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
printf 'record\tpanel\tcloudpanel\n'
python3 -I - "${2:-}/home/clp/htdocs/app/data/db.sq3" <<'PY'
import json
import sqlite3
import sys
import urllib.parse

# A column that a release does not have is left out of its rows.
TABLES = {
    "site": "id type domain_name root_directory user reverse_proxy_url",
    "php_settings": "site_id php_version",
    "database": "site_id name database_server_id",
    "database_server": "id host",
    "cron_job": "site_id minute hour day month weekday command",
    "ssh_user": "site_id user_name",
    "ftp_user": "site_id user_name home_directory",
    "nodejs_settings": "site_id nodejs_version port",
    "python_settings": "site_id python_version port",
}
sys.excepthook = lambda _kind, why, _at: print("record\tfailed\t%s" % " ".join(str(why).split()))
db = sqlite3.connect("file:%s?mode=ro" % urllib.parse.quote(sys.argv[1]), uri=True, timeout=60)
for table, wanted in TABLES.items():
    has = {row[1] for row in db.execute('PRAGMA table_info("%s")' % table)}
    if table == "site" and not {"id", "domain_name", "user"} <= has:
        raise ValueError("the site table has another form")
    columns = [name for name in wanted.split() if name in has]
    if columns:
        names = ", ".join('"%s"' % name for name in columns)
        for row in db.execute('SELECT %s FROM "%s"' % (names, table)):
            print("record\t%s\t%s" % (table, json.dumps(dict(zip(columns, row)))))
print("record\tend\t")
PY
)
cloudpanel "$@" </dev/null
under=${2:-}
database_login cloudpanel
