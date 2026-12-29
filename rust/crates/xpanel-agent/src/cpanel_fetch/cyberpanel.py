# Describes one CyberPanel site: meta.xml as the panel's own backup writes it, stream.json with what
# that has no place for, and the site's web server files and certificates. The panel's records are
# read here, by the models every release has: its backup functions change with the release. The
# names of the site's databases go to <work>/dumps, and a login for their server to <work>/login.
import json, os, re, shutil, subprocess, sys
from xml.etree import ElementTree
sys.path.insert(0, '/usr/local/CyberCP')
os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'CyberCP.settings')
import django
django.setup()
from django.db.utils import ProgrammingError
from backup.models import DBUsers
from databases.models import GlobalUserDB
from dns.models import Records
from ftp.models import Users as FtpUsers
from loginSystem.models import Administrator
from mailServer.models import Domains, EUsers, Forwardings, Pipeprograms
from plogical.mysqlUtilities import mysqlUtilities
from websiteFunctions.models import Websites
@NAMED_FILE@
site, out, work, home = sys.argv[1:]
website = Websites.objects.get(domain=site)
admin = website.admin
children = list(website.childdomains_set.all())
aliases = [a.aliasDomain for a in website.aliasdomains_set.all()]
word = lambda v: v.decode() if isinstance(v, bytes) else v


def said(*command):
    ran = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    return ran.stdout.decode(errors='replace') if ran.returncode == 0 else ''


def text(path):
    if not os.path.isfile(path):
        return ''
    with open(path, encoding='utf-8', errors='replace') as f:
        return f.read()


def add(parent, tag, **fields):
    node = ElementTree.SubElement(parent, tag)
    for name, value in fields.items():
        ElementTree.SubElement(node, name).text = str(value)
    return node


# The login of the panel for its database server: a word for this server's root, or a whole login.
login = text('/etc/cyberpanel/mysqlPassword')
try:
    known = json.loads(login)
    login = {k: known['mysql' + k] for k in ('user', 'password', 'host', 'port')}
except (KeyError, TypeError, ValueError):
    login = {'user': 'root', 'password': login.split('\n')[0].strip()}
with open(work + '/login', 'w', encoding='utf-8') as f:
    f.write('[client]\n')
    f.writelines('%s="%s"\n' % (k, str(v).replace('\\', '\\\\').replace('"', '\\"')) for k, v in login.items())
cursor = mysqlUtilities.setupConnection()[1]
if not cursor:
    sys.exit("the database server refuses the panel's login")

meta = ElementTree.Element('metaFile')
for name, value in (
        ('BackupWholeDir', 1), ('masterDomain', site), ('phpSelection', website.phpSelection),
        ('externalApp', website.externalApp), ('userName', admin.userName),
        ('userPassword', admin.password), ('email', admin.email)):
    ElementTree.SubElement(meta, name).text = str(value)
listed = add(meta, 'ChildDomains')
for c in children:
    add(listed, 'domain', domain=c.domain, phpSelection=c.phpSelection, path=c.path, state=getattr(c, 'state', 1))
listed = add(meta, 'Aliases')
for a in aliases:
    ElementTree.SubElement(listed, 'alias').text = a
# Every account granted a database, made by the panel or beside it, but not the ones of the server
# and those phpMyAdmin signs the panel's users in with.
cursor.execute('SELECT User, Host, Db FROM mysql.db')
granted = [[word(v) for v in row] for row in cursor.fetchall()]
visitors = set(GlobalUserDB.objects.values_list('username', flat=True))
listed = add(meta, 'Databases')
databases, accounts = [], set()
for d in website.databases_set.all():
    databases.append(d.dbName)
    node = add(listed, 'database', dbName=d.dbName)
    for user, host, name in granted:
        servers = user in ('', 'root', 'cyberpanel') or user.startswith('cp-pma-') or user in visitors and user != d.dbUser
        if host and not servers and name.replace('\\', '') == d.dbName:
            stored = DBUsers.objects.filter(user=user, host=host).values_list('password', flat=True).first()
            add(node, 'databaseUsers', dbUser=user, dbHost=host, password=stored or '')
            accounts.add((user, host))
grants = []
for account in sorted(accounts):
    cursor.execute('SHOW GRANTS FOR %s@%s', account)
    grants += [word(row[0]) for row in cursor.fetchall()]
ElementTree.ElementTree(meta).write(out + '/meta.xml', encoding='utf-8', xml_declaration=True)
with open(work + '/dumps', 'w') as f:
    f.writelines(name + '\n' for name in databases)

passwords = {}
for name, prefix in [(site, '')] + [(c.domain, c.domain + '.') for c in children]:
    served = ''
    # Older releases suspend a site by the name of this folder.
    for folder in (name, name + '-suspended'):
        conf = '/usr/local/lsws/conf/vhosts/%s/vhost.conf' % folder
        if os.path.exists(conf):
            shutil.copy(conf, '%s/%svhost.conf' % (out, prefix))
            served = text(conf)
            break
    # The password files its folders ask, and a certificate that lies elsewhere.
    for path in re.findall(r'userDB\s*\{[^}]*?location\s+(\S+)', served):
        path = path.replace('$VH_ROOT', '/home/' + site).replace('$VH_NAME', name)
        found = named_file(path, ('nobody', 'lsadm', website.externalApp))
        if found is not None:
            passwords[path] = found.decode(errors='replace')
    named = [re.search(r'^\s*%s\s+(\S+)' % key, served, re.M) for key in ('certFile', 'keyFile')]
    pair = [m.group(1) for m in named if m]
    live = ['/etc/letsencrypt/live/%s/%s.pem' % (name, kind) for kind in ('fullchain', 'privkey')]
    files = [] if len(pair) < 2 or pair[0].startswith(os.path.dirname(live[0]) + '/') else [named_file(p) for p in pair]
    if not files or None in files:
        pair, files = live, [named_file(p) for p in live]
    if None not in files:
        for found, kind in zip(files, ('fullchain', 'privkey')):
            with open('%s/%s.%s.pem' % (out, name, kind), 'wb') as f:
                f.write(found)
        with open(work + '/certificates', 'a') as f:
            f.write(pair[0] + '\n')


def may(user, right):
    try:
        rights = json.loads(user.acl.config)
    except (AttributeError, TypeError, ValueError):
        rights = {}
    return str(rights.get(right, getattr(user.acl, right, 0))) == '1'


# The reseller above the site: its own user, or the one who made that user. An administrator is none.
line = [admin] + list(Administrator.objects.filter(pk=admin.owner))
resellers = [u.userName for u in line if not may(u, 'adminStatus') and (may(u, 'createNewUser') or may(u, 'resellerCenter'))]
owner = resellers[0] if resellers else None
several = admin.userName != owner and not may(admin, 'adminStatus') and Websites.objects.filter(admin=admin).count() > 1
names = [site] + [c.domain for c in children] + aliases
taken = list(Domains.objects.filter(domain__in=names).values_list('domain', flat=True))
mail = {site} | {c.domain for c in children if c.domain in taken}
# The mail server opens the folder a mailbox's record names: the domain's is two above it.
boxes, elsewhere, emails = {}, [], []
for u in EUsers.objects.filter(emailOwner_id__in=mail).order_by('email'):
    emails.append({'email': u.email, 'password': u.password})
    local, domain = u.email.rsplit('@', 1)
    named = re.fullmatch(r'maildir:(/[^\t\n]*)/%s/Maildir/?' % re.escape(local), u.mail or '')
    if not named and u.mail or named and boxes.setdefault(domain, named.group(1)) != named.group(1):
        elsewhere.append(u.email)
try:
    from websiteFunctions.models import DockerSites
    containers = [d.SiteName for d in DockerSites.objects.filter(admin=website)]
except (ImportError, ProgrammingError):
    containers = []
try:
    from mailServer.models import PatternForwarding
    patterns = ['%s (%s)' % (p.pattern, p.domain_id) for p in PatternForwarding.objects.filter(domain_id__in=mail)]
except (ImportError, ProgrammingError):
    patterns = []
below = tuple('.' + name for name in names if name)
of_site = lambda rows: [r for r in rows if r.source.rsplit('@', 1)[-1] in mail]
# The FTP server lets a login in whatever its status says, unless its own question asks for it.
asks = [text('/etc/pure-ftpd/' + f) for f in ('pureftpd-mysql.conf', 'db/mysql.conf')]
by_status = any(re.search(r'^\s*MYSQLGetPW\s.*\bstatus\b', t, re.M | re.I) for t in asks)
# What the panel, its web server and wp-cli write into the home for themselves stays out of the copy,
# with its size in the review: logs, backups and caches. A customer's own file beside it, or his own
# folder of such a name, moves with the site. A local store of incremental backups is known by the
# parts every one has.
written = {
    '.wp-cli': r'cache',
    'logs': r'[\w.-]+\.(access|error)_log[\w.-]*|bwmeta',
    'backup': r'backup-[\w.-]+-(\d\d\.\d\d\.\d{4}_\d\d-\d\d-\d\d|\d\d-\d\d-\d\d-\w{3}-\w{3}-\d{4})(\.tar\.gz)?'
              r'|status|backupFileName|startBackup|BackupRoot|pid',
}
stores = ('incbackup', 'incrementalbackups')
excluded, left_out = [], []
for folder in tuple(written) + stores + ('lscache',):
    path = '/%s/%s' % (home, folder)
    if os.path.islink(path) or not os.path.isdir(path):
        continue
    held = os.listdir(path)
    whole = folder == 'lscache' or folder in stores and {'config', 'data', 'keys', 'snapshots'} <= set(held)
    own = held if whole else [n for n in held if re.fullmatch(written.get(folder, '(?!)'), n, re.A)]
    lines = [folder] if len(own) == len(held) else [folder + '/' + n for n in own]
    excluded += lines
    if own:
        # A file that goes while it is counted ends no transfer.
        ran = subprocess.run(['du', '-scb', '--'] + ['/%s/%s' % (home, n) for n in lines],
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        left_out.append([folder, int(ran.stdout.split()[-2])])
# The address the panel writes into its zones, and the ones the server has.
addresses = text('/etc/cyberpanel/machineIP').split()
addresses += [a for a in said('hostname', '-I').split() if a not in addresses]
with open(out + '/stream.json', 'w') as f:
    json.dump({
        'addresses': addresses,
        'passwords': passwords,
        'suspended': website.state == 0,
        'owner': owner,
        'customer': admin.userName if several else None,
        'signs_in': admin.state != 'SUSPENDED',
        'package': {f: str(getattr(website.package, f)) for f in (
            'packageName', 'diskSpace', 'enforceDiskLimits', 'bandwidth', 'emailAccounts', 'dataBases',
            'ftpAccounts', 'allowedDomains', 'allowFullDomain', 'memoryLimitMB', 'cpuCores', 'procHardLimit',
            'ioLimitMBPS', 'inodeLimit') if getattr(website.package, f, None) is not None},
        'cron': said('crontab', '-l', '-u', website.externalApp),
        'ftp': [{'user': u.user, 'dir': u.dir, 'password': u.password, 'active': not by_status or str(u.status) == '1'}
                for u in FtpUsers.objects.filter(domain=website)],
        'mail_domains': taken,
        'forwardings': [[r.source, r.destination] for r in of_site(Forwardings.objects.all())],
        'pipes': [r.source for r in of_site(Pipeprograms.objects.all())],
        'patterns': patterns,
        'mail_elsewhere': elsewhere,
        'containers': containers,
        'records': [[r.type or '', r.name or '', r.content or '', r.prio, max(r.ttl or 0, 0), bool(r.disabled)]
                    for r in Records.objects.order_by('id') if ('.' + (r.name or '').strip('. ').lower()).endswith(below)],
        'emails': emails,
        'grants': ''.join(g + ';\n' for g in grants),
        'left_out': left_out,
    }, f)
with open(work + '/excluded', 'w') as f:
    f.writelines(name + '\n' for name in excluded)
with open(work + '/childmail', 'w') as f:
    f.writelines('%s\t%s\n' % (d, boxes.get(d, '/home/vmail/' + d)) for d in sorted(mail))
