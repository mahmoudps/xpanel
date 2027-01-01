<?php
// Its command line installer stores any name; its sign-in page then refuses what is not of this form.
preg_match('/^[a-z0-9._@-]+$/', $app['adminName']) === 1 && $app['adminName'] !== 'guest'
    || xpanel_stop('Moodle takes only small Latin letters, digits and the marks . _ - @ in the name of a user, and not "guest"');

// MariaDB 11.6 and newer give a new database a collation Moodle does not know, and its installer then
// says that the database is not Unicode. This is the one its config-dist.php names.
$db = new mysqli($app['database']['host'], $app['database']['user'], $app['database']['password'], $app['database']['name']);
$db->query('ALTER DATABASE `' . str_replace('`', '``', $app['database']['name']) . '` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci');
