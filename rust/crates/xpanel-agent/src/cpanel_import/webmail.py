# The webmail of CyberPanel, whose tables lie in the panel's own database: rows as webmail.sh has them.
import glob, os, sys
sys.path.insert(0, sys.argv.pop(1))
os.environ['DJANGO_SETTINGS_MODULE'] = 'CyberCP.settings'
import django
django.setup()
from django.db import connection
from websiteFunctions.models import ChildDomains
site, part, login = sys.argv[1:4]
after, limit, room, most = map(int, sys.argv[4:8])
domains = sys.argv[8:]


def rows(statement, *values):
    with connection.cursor() as cursor:
        cursor.execute(statement, values)
        return cursor.fetchall()


def say(kind, *words):
    # A text goes out in hexadecimal, a number as it is.
    print(kind, *[int(w) if isinstance(w, int) else w.encode('utf-8', 'replace').hex() for w in words], sep='\t')


def card(name, email, phone, organization, notes):
    lines = ['BEGIN:VCARD', 'VERSION:3.0']
    for key, value in ('FN', name or email), ('EMAIL', email), ('TEL', phone), ('ORG', organization), ('NOTE', notes):
        for plain, sent in ('\\', '\\\\'), ('\r', ''), ('\n', '\\n'), (',', '\\,'), (';', '\\;'):
            value = value.replace(plain, sent)
        if value:
            lines.append(key + ':' + value)
    return '\r\n'.join(lines + ['END:VCARD', ''])


if not domains:
    domains = [site, *ChildDomains.objects.filter(master__domain=site).values_list('domain', flat=True)]
for domain in domains if part != 'page' else []:
    if any(os.path.getsize(f) for client in ('snappymail', 'rainloop') for f in glob.glob(
            '/usr/local/lscp/cyberpanel/%s/data/_data_/_default_/storage/%s/*/AddressBook.sqlite' % (client, glob.escape(domain)))):
        print('left', 'webmail', 'SnappyMail', sep='\t')
        break
if 'wm_contacts' not in connection.introspection.table_names():
    sys.exit()
print('store', 'cyberpanel', sep='\t')
if part == 'page':
    users = [login]
else:
    known = rows('SELECT DISTINCT LOWER(owner_email) FROM wm_contacts UNION SELECT LOWER(owner_email) FROM wm_contact_groups'
                 ' UNION SELECT LOWER(email_account) FROM wm_settings')
    own = {domain.lower() for domain in domains}
    users = sorted(user for user, in known if user.rpartition('@')[2] in own)
held = {}
for user in users:
    size = 'SELECT COUNT(*), COALESCE(SUM(300 + LENGTH(display_name) + LENGTH(email_address) + LENGTH(notes)), 0) FROM wm_contacts WHERE LOWER(owner_email) = %s'
    held[user] = [int(n) for n in rows(size, user)[0]]
for at, user in enumerate(sorted(users, key=lambda user: held[user][1]), 1):
    count, size = held[user]
    follow = part != 'whole' or size <= room
    if follow:
        room -= size
    groups = rows('SELECT id, name FROM wm_contact_groups WHERE LOWER(owner_email) = %s ORDER BY id', user)
    sender = rows("SELECT display_name, signature_html FROM wm_settings WHERE LOWER(email_account) = %s AND (display_name <> '' OR signature_html <> '')", user)
    say('user', at, user, count, len(groups), len(sender), 0, follow)
    if part == 'count' or not follow:
        continue
    for number, name in groups:
        say('group', at, number, name)
    sent = rows('SELECT id, display_name, email_address, phone, organization, notes FROM wm_contacts'
                ' WHERE LOWER(owner_email) = %s AND id > %s ORDER BY id LIMIT %s', user, after, limit)
    if sent:
        for group, contact in rows('SELECT m.group_id, m.contact_id FROM wm_contact_group_members m JOIN wm_contact_groups g ON g.id = m.group_id'
                                   ' WHERE LOWER(g.owner_email) = %s AND m.contact_id BETWEEN %s AND %s', user, sent[0][0], sent[-1][0]):
            say('member', group, contact)
    for number, name, email, phone, organization, notes in sent:
        text = card(name, email, phone, organization, notes)
        large = len(text.encode('utf-8', 'replace')) > most
        say('contact', at, number, name, email, '', '', '' if large else text, large)
    if after == 0:
        for name, signature in sender:
            say('identity', at, 1, 1, name, '', user, '', '', 1, signature)
