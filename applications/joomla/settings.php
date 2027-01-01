<?php
// The installer goes on after some failures, so what it leaves is looked at here.
is_dir('installation') && xpanel_stop('Joomla left its installation folder in place.');
is_file('configuration.php') || xpanel_stop('Joomla wrote no configuration.');
require 'libraries/vendor/autoload.php';
require 'configuration.php';
$settings = new Joomla\Registry\Registry(new JConfig());
$db = new mysqli($settings['host'], $settings['user'], $settings['password'], $settings['db']);
$db->query("SELECT 1 FROM `{$settings['dbprefix']}users`")->num_rows === 1 || xpanel_stop('Joomla made no administrator.');
// Its installer removes tags from the name of the site; the settings page of Joomla does not.
$settings->set('sitename', $app['title']);
$settings->set('fromname', $app['title']);
chmod('configuration.php', 0640);
file_put_contents('configuration.php', $settings->toString('PHP', ['class' => 'JConfig', 'closingtag' => false]))
    || xpanel_stop('configuration.php could not be written.');
