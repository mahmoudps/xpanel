export interface FeatureCatalogEntry {
  readonly groupId: string
  readonly key: string
  readonly en: string
  readonly ar: string
}

export interface FeatureGroupMeta {
  readonly id: string
  readonly en: string
  readonly ar: string
}

export const FEATURE_GROUPS: readonly FeatureGroupMeta[] = [
  { id: 'files', en: 'Files', ar: 'الملفات' },
  { id: 'databases', en: 'Databases', ar: 'قواعد البيانات' },
  { id: 'domains', en: 'Domains', ar: 'النطاقات' },
  { id: 'email', en: 'Email', ar: 'البريد الإلكتروني' },
  { id: 'metrics', en: 'Metrics', ar: 'المقاييس' },
  { id: 'security', en: 'Security', ar: 'الأمان' },
  { id: 'software', en: 'Software', ar: 'البرمجيات' },
  { id: 'advanced', en: 'Advanced', ar: 'متقدم' },
  { id: 'preferences', en: 'Preferences', ar: 'التفضيلات' },
  { id: 'interface', en: 'Interface', ar: 'الواجهة' },
]

export const XPANEL_FEATURE_CATALOG: readonly FeatureCatalogEntry[] = [
  { groupId: 'files', key: 'filemanager', en: 'File Manager', ar: 'مدير الملفات' },
  { groupId: 'files', key: 'file-trash', en: 'Trash', ar: 'سلة المهملات' },
  { groupId: 'files', key: 'html-editor', en: 'HTML Editor', ar: 'محرر HTML' },
  { groupId: 'files', key: 'images', en: 'Images', ar: 'الصور' },
  { groupId: 'files', key: 'directory-privacy', en: 'Directory Privacy', ar: 'خصوصية المجلدات' },
  { groupId: 'files', key: 'disk-usage', en: 'Disk Usage', ar: 'استخدام القرص' },
  { groupId: 'files', key: 'web-disk', en: 'Web Disk', ar: 'قرص الويب' },
  { groupId: 'files', key: 'ftpaccts', en: 'FTP Accounts', ar: 'حسابات FTP' },
  { groupId: 'files', key: 'ftp-connections', en: 'FTP Connections', ar: 'اتصالات FTP' },
  { groupId: 'files', key: 'backup', en: 'Backup', ar: 'النسخ الاحتياطي' },
  { groupId: 'files', key: 'git-version-control', en: 'Git Version Control', ar: 'إدارة Git' },
  { groupId: 'files', key: 'gitweb', en: 'Git History Browser', ar: 'متصفح سجل Git' },
  { groupId: 'files', key: 'file-restoration', en: 'File and Directory Restoration', ar: 'استعادة الملفات والمجلدات' },

  { groupId: 'databases', key: 'phpmyadmin', en: 'phpMyAdmin', ar: 'phpMyAdmin' },
  { groupId: 'databases', key: 'mysql', en: 'MariaDB / MySQL Databases', ar: 'قواعد بيانات MariaDB' },
  { groupId: 'databases', key: 'remote-database-access', en: 'Remote Database Access', ar: 'الوصول البعيد لقواعد البيانات' },
  { groupId: 'databases', key: 'postgresql-databases', en: 'PostgreSQL Databases', ar: 'قواعد بيانات PostgreSQL' },
  { groupId: 'databases', key: 'postgresql-database-wizard', en: 'PostgreSQL Database Wizard', ar: 'معالج قواعد بيانات PostgreSQL' },
  { groupId: 'databases', key: 'phppgadmin', en: 'phpPgAdmin', ar: 'phpPgAdmin' },

  { groupId: 'domains', key: 'domains', en: 'Domains', ar: 'النطاقات' },
  { groupId: 'domains', key: 'force-https-redirect', en: 'Force HTTPS Redirect', ar: 'إجبار التحويل إلى HTTPS' },
  { groupId: 'domains', key: 'addondomains', en: 'Create a New Domain', ar: 'إنشاء نطاق جديد' },
  { groupId: 'domains', key: 'manage-domain', en: 'Manage the Domain', ar: 'إدارة النطاق' },
  { groupId: 'domains', key: 'redirects', en: 'Redirects', ar: 'إعادة التوجيه' },
  { groupId: 'domains', key: 'zone-editor', en: 'Zone Editor', ar: 'محرر منطقة DNS' },
  { groupId: 'domains', key: 'dnssec', en: 'DNSSEC', ar: 'DNSSEC' },
  { groupId: 'domains', key: 'dynamic-dns', en: 'Dynamic DNS', ar: 'DNS الديناميكي' },
  { groupId: 'domains', key: 'site-publisher', en: 'Site Publisher', ar: 'ناشر المواقع' },

  { groupId: 'email', key: 'popaccts (Email Accounts)', en: 'Email Accounts', ar: 'حسابات البريد' },
  { groupId: 'email', key: 'Forwarder Manager', en: 'Forwarders', ar: 'إعادة التوجيه' },
  { groupId: 'email', key: 'emaildomainfwd (Email Domain Forwarding)', en: 'Domain Forwarders', ar: 'إعادة توجيه النطاق' },
  { groupId: 'email', key: 'changemx (Email Routing)', en: 'Email Routing', ar: 'توجيه البريد' },
  { groupId: 'email', key: 'Autoresponders', en: 'Autoresponders', ar: 'الردود التلقائية' },
  { groupId: 'email', key: 'defaultaddress (Default Address)', en: 'Default Address (Catch-all)', ar: 'العنوان الافتراضي' },
  { groupId: 'email', key: 'Mailing Lists', en: 'Mailing Lists', ar: 'القوائم البريدية' },
  { groupId: 'email', key: 'Email Trace', en: 'Track Delivery', ar: 'تتبع التسليم' },
  { groupId: 'email', key: 'Email Filtering Manager', en: 'Global Email Filters', ar: 'مرشحات البريد العامة' },
  { groupId: 'email', key: 'emailauth (Email Deliverability)', en: 'Email Deliverability', ar: 'قابلية تسليم البريد' },
  { groupId: 'email', key: 'Address Importer', en: 'Address Importer', ar: 'مستورد العناوين' },
  { groupId: 'email', key: 'spamassassin, spambox (Apache SpamAssassin, Spam Box)', en: 'Spam Filters', ar: 'مرشحات الرسائل المزعجة' },
  { groupId: 'email', key: 'Encryption (PGP/GPG)', en: 'Encryption (GnuPG Keys)', ar: 'تشفير البريد (GnuPG)' },
  { groupId: 'email', key: 'boxtrapper (BoxTrapper)', en: 'Sender Verification', ar: 'التحقق من المرسل' },
  { groupId: 'email', key: 'Configure Greylisting', en: 'Greylisting', ar: 'القائمة الرمادية' },
  { groupId: 'email', key: 'emailarchive (Email Archiving)', en: 'Email Archive', ar: 'أرشفة البريد' },
  { groupId: 'email', key: 'Calendars and Contacts', en: 'Calendars and Contacts', ar: 'التقويمات وجهات الاتصال' },
  { groupId: 'email', key: 'email_disk_usage (Email Disk Usage)', en: 'Email Disk Usage', ar: 'استخدام قرص البريد' },

  { groupId: 'metrics', key: 'Latest Visitors', en: 'Visitors', ar: 'الزوار' },
  { groupId: 'metrics', key: 'Error Log', en: 'Errors', ar: 'سجل الأخطاء' },
  { groupId: 'metrics', key: 'bandwidth (Bandwidth Stats)', en: 'Bandwidth', ar: 'النطاق الترددي' },
  { groupId: 'metrics', key: 'Raw Access Logs', en: 'Raw Access Logs', ar: 'سجلات الوصول الخام' },
  { groupId: 'metrics', key: 'Awstats', en: 'Web Statistics (AWStats)', ar: 'إحصائيات الويب (AWStats)' },
  { groupId: 'metrics', key: 'Analog Stats', en: 'Analog Reports', ar: 'تقارير Analog' },
  { groupId: 'metrics', key: 'Webalizer', en: 'Webalizer Reports', ar: 'تقارير Webalizer' },
  { groupId: 'metrics', key: 'Metrics Editor', en: 'Metrics Editor', ar: 'محرر المقاييس' },
  { groupId: 'metrics', key: 'account-usage-stats', en: 'Account Usage Statistics', ar: 'إحصائيات استخدام الحساب' },
  { groupId: 'metrics', key: 'resource-usage', en: 'Resource usage', ar: 'استخدام الموارد' },

  { groupId: 'security', key: 'SSH Access & Terminal', en: 'SSH Access (Key Manager)', ar: 'وصول SSH (إدارة المفاتيح)' },
  { groupId: 'security', key: 'IP Blocker', en: 'IP Blocker', ar: 'حظر عناوين IP' },
  { groupId: 'security', key: 'SSL/TLS', en: 'SSL Private Keys', ar: 'مفاتيح SSL الخاصة' },
  { groupId: 'security', key: 'sslinstall (SSL Host Installer)', en: 'Install and Manage SSL for Sites', ar: 'تثبيت وإدارة شهادات SSL' },
  { groupId: 'security', key: 'AutoSSL', en: 'SSL/TLS Status', ar: 'حالة SSL/TLS' },
  { groupId: 'security', key: 'apitokens (Manage API Tokens)', en: 'Manage API Tokens', ar: 'إدارة رموز API' },
  { groupId: 'security', key: 'Hotlink Protection', en: 'Hotlink Protection', ar: 'حماية الروابط المباشرة' },
  { groupId: 'security', key: 'Leech Protect', en: 'Leech Protection', ar: 'حماية الاستنزاف' },
  { groupId: 'security', key: 'security-policy', en: 'Security Policy', ar: 'سياسة الأمان' },
  { groupId: 'security', key: 'ModSecurity Domain Manager', en: 'ModSecurity (WAF)', ar: 'جدار حماية تطبيقات الويب' },
  { groupId: 'security', key: 'Two-Factor Authentication', en: 'Two-Factor Authentication', ar: 'المصادقة الثنائية' },

  { groupId: 'software', key: 'modules-php-pear', en: 'PHP PEAR Packages', ar: 'حزم PHP PEAR' },
  { groupId: 'software', key: 'modules-perl', en: 'Perl Modules', ar: 'وحدات Perl' },
  { groupId: 'software', key: 'optimizews', en: 'Optimize Website', ar: 'تحسين الموقع' },
  { groupId: 'software', key: 'multiphp-ini-editor', en: 'MultiPHP INI Editor', ar: 'محرر MultiPHP INI' },
  { groupId: 'software', key: 'application-manager', en: 'Application Manager', ar: 'مدير التطبيقات' },
  { groupId: 'software', key: 'web-apps', en: 'Web Apps', ar: 'تطبيقات الويب' },
  { groupId: 'software', key: 'php-version-selector', en: 'PHP version and extensions', ar: 'إصدار وإضافات PHP' },
  { groupId: 'software', key: 'nodejs-apps', en: 'Node.js apps', ar: 'تطبيقات Node.js' },
  { groupId: 'software', key: 'python-apps', en: 'Python apps', ar: 'تطبيقات Python' },
  { groupId: 'software', key: 'ruby-apps', en: 'Ruby apps', ar: 'تطبيقات Ruby' },

  { groupId: 'advanced', key: 'ssh', en: 'Terminal', ar: 'الطرفية' },
  { groupId: 'advanced', key: 'cron', en: 'Cron Jobs', ar: 'المهام المجدولة' },
  { groupId: 'advanced', key: 'nettools', en: 'Track DNS', ar: 'أدوات الشبكة وDNS' },
  { groupId: 'advanced', key: 'indexmanager', en: 'Indexes', ar: 'فهارس المجلدات' },
  { groupId: 'advanced', key: 'errpgs', en: 'Error Pages', ar: 'صفحات الأخطاء' },
  { groupId: 'advanced', key: 'handlers', en: 'Apache Handlers', ar: 'معالجات Apache' },
  { groupId: 'advanced', key: 'mime', en: 'MIME Types', ar: 'أنواع MIME' },
  { groupId: 'advanced', key: 'clamavconnector_scan', en: 'Virus Scanner', ar: 'فاحص الفيروسات' },
  { groupId: 'advanced', key: 'api_shell', en: 'API Shell', ar: 'مستكشف API' },
  { groupId: 'advanced', key: 'nginx-cache-control', en: 'Reverse-Proxy Cache Control', ar: 'التحكم في ذاكرة التخزين المؤقت' },

  { groupId: 'preferences', key: 'account-preferences', en: 'Account Preferences', ar: 'تفضيلات الحساب' },
  { groupId: 'preferences', key: 'password', en: 'Password & Security', ar: 'كلمة المرور والأمان' },
  { groupId: 'preferences', key: 'setlang', en: 'Change Language', ar: 'تغيير اللغة' },
  { groupId: 'preferences', key: 'user-manager', en: 'Service Users', ar: 'مستخدمو الخدمات' },
  { groupId: 'preferences', key: 'manage-team', en: 'Manage Team', ar: 'إدارة الفريق' },
  { groupId: 'preferences', key: 'team-audit-log', en: 'Team Audit Log', ar: 'سجل تدقيق الفريق' },
  { groupId: 'preferences', key: 'style', en: 'Theme Switching', ar: 'تبديل المظهر' },

  { groupId: 'interface', key: 'xpanel-tools-home', en: 'Tools Home', ar: 'الرئيسية للأدوات' },
  { groupId: 'interface', key: 'xpanel-global-search', en: 'Tool Search', ar: 'البحث عن الأدوات' },
  { groupId: 'interface', key: 'xpanel-notifications', en: 'Notifications', ar: 'الإشعارات' },
  { groupId: 'interface', key: 'xpanel-general-info', en: 'General Information Panel', ar: 'لوحة المعلومات العامة' },
  { groupId: 'interface', key: 'xpanel-usage-stats-panel', en: 'Usage Statistics Panel', ar: 'لوحة إحصائيات الاستخدام' },
  { groupId: 'interface', key: 'xpanel-server-information', en: 'Server Information', ar: 'معلومات الخادم' },
  { groupId: 'interface', key: 'xpanel-onboarding-assistant', en: 'Getting Started Assistant', ar: 'مساعد البدء' },
]
