<?php
// What `core:update` of Joomla does after it has copied the files: the steps of the database, the
// extensions that went, the files that are no longer part of it.
@unlink('administrator/cache/autoload_psr4.php');
// As its console application does, or the parts of the site that ask for an address find none.
$_SERVER['HTTP_HOST'] = preg_replace('~^https?://~', '', $app['server']);
$_SERVER['REQUEST_URI'] = $app['path'] . '/';
$_SERVER['HTTPS'] = str_starts_with($app['url'], 'https:') ? 'on' : 'off';
define('_JEXEC', 1);
define('JPATH_BASE', $app['folder']);
require JPATH_BASE . '/includes/defines.php';
require JPATH_BASE . '/includes/framework.php';
$container = Joomla\CMS\Factory::getContainer();
$container->alias('session', 'session.cli')->alias(Joomla\Session\SessionInterface::class, 'session.cli');
$joomla = Joomla\CMS\Factory::$application = $container->get(Joomla\Console\Application::class);
$joomla->createExtensionNamespaceMap();
Joomla\CMS\Plugin\PluginHelper::importPlugin('behaviour', null, true, $joomla->getDispatcher());
foreach (['lib_joomla', '', 'com_joomlaupdate', 'com_installer'] as $words) {
    $joomla->getLanguage()->load($words, JPATH_ADMINISTRATOR);
}
$update = $joomla->bootComponent('com_joomlaupdate')->getMVCFactory()->createModel('Update', 'Administrator');
$done = $update->finaliseUpgrade();
$errors = array_map(fn ($error) => $error instanceof Throwable ? $error->getMessage() : $error, $update->getErrors());
$done && !$errors || xpanel_stop('Joomla could not finish its update: ' . implode('; ', $errors));
$update->resetUpdateSource();
@unlink('administrator/cache/autoload_psr4.php');

$tables = $joomla->bootComponent('com_installer')->getMVCFactory()->createModel('Database', 'Administrator');
$tables->setState('filter.extension_id', Joomla\CMS\Extension\ExtensionHelper::getExtensionRecord('joomla', 'file')->extension_id);
$state = $tables->getItems()[0];
$state['errorsCount'] && xpanel_stop('The tables of Joomla are not as the new version needs them: ' . strip_tags(implode('; ', $state['errorsMessage'])));
