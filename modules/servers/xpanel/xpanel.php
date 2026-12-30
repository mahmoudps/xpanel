<?php

/**
 * WHMCS server module for xPanel: hosting accounts, sign-in, usage and the list of accounts,
 * through the billing connection of the server (xWHM, WHMCS).
 */

use WHMCS\Database\Capsule;
use WHMCS\Module\Server\Xpanel\Client;
use WHMCS\Module\Server\Xpanel\ClientError;

if (!defined('WHMCS')) {
    exit('This file cannot be opened directly');
}

require_once __DIR__ . '/lib/Client.php';

function xpanel_MetaData()
{
    return [
        'DisplayName' => 'xPanel',
        'APIVersion' => '1.1',
        'RequiresServer' => true,
        'DefaultNonSSLPort' => '2087',
        'DefaultSSLPort' => '2087',
        'ServiceSingleSignOnLabel' => Client::text('signIn'),
        // Every call names the account by its username, so Sync Accounts pairs by it too.
        'ListAccountsUniqueIdentifierDisplayName' => 'Username',
        'ListAccountsUniqueIdentifierField' => 'username',
        'ListAccountsProductField' => 'configoption1',
    ];
}

function xpanel_ConfigOptions()
{
    return [
        'package' => [
            'FriendlyName' => Client::text('package'),
            'Type' => 'text',
            'Size' => '40',
            'Description' => Client::text('packageHint'),
            'Loader' => 'xpanel_LoadPackages',
            'SimpleMode' => true,
        ],
    ];
}

function xpanel_LoadPackages(array $params)
{
    $packages = Client::fromParams($params)->call('ListPackages')['packages'];
    return array_combine($packages, $packages);
}

function xpanel_TestConnection(array $params)
{
    try {
        Client::fromParams($params)->call('TestConnection');
        return ['success' => true, 'error' => ''];
    } catch (ClientError $e) {
        return ['success' => false, 'error' => $e->getMessage()];
    }
}

function xpanel_CreateAccount(array $params)
{
    if (($params['producttype'] ?? '') === 'reselleraccount') {
        return Client::text('errorReseller');
    }
    if (trim((string) $params['configoption1']) === '') {
        return Client::text('errorNoPackage');
    }
    return xpanel_carryOut($params, 'CreateAccount', [
        'password' => $params['password'],
        'package' => $params['configoption1'],
        'email' => $params['clientsdetails']['email'] ?? '',
    ]);
}

function xpanel_SuspendAccount(array $params)
{
    return xpanel_carryOut($params, 'SuspendAccount', ['reason' => $params['suspendreason'] ?? '']);
}

function xpanel_UnsuspendAccount(array $params)
{
    return xpanel_carryOut($params, 'UnsuspendAccount');
}

function xpanel_TerminateAccount(array $params)
{
    return xpanel_carryOut($params, 'TerminateAccount');
}

function xpanel_ChangePackage(array $params)
{
    if (trim((string) $params['configoption1']) === '') {
        return Client::text('errorNoPackage');
    }
    return xpanel_carryOut($params, 'ChangePackage', ['package' => $params['configoption1']]);
}

function xpanel_ChangePassword(array $params)
{
    return xpanel_carryOut($params, 'ChangePassword', ['password' => $params['password']]);
}

/**
 * How every call names its account. The username of a refused order may be another customer's, so
 * the panel checks the domain too.
 */
function xpanel_account(array $params): array
{
    return ['username' => $params['username'], 'domain' => $params['domain']];
}

/** Runs one action on the account of the service and answers as WHMCS expects. */
function xpanel_carryOut(array $params, string $action, array $fields = [])
{
    try {
        Client::fromParams($params)->call($action, $fields + xpanel_account($params));
        return 'success';
    } catch (ClientError $e) {
        return $e->getMessage();
    }
}

/** A link that signs in once, within a minute. The customer and the staff use the same one. */
function xpanel_ServiceSingleSignOn(array $params)
{
    $service = Capsule::table('tblhosting')->where('id', $params['serviceid'])->first();
    if (($service->domainstatus ?? '') !== 'Active') {
        return ['success' => false, 'errorMsg' => Client::text('notActive')];
    }
    try {
        $answer = Client::fromParams($params)->call('SignIn', xpanel_account($params));
        return ['success' => true, 'redirectTo' => $answer['url']];
    } catch (ClientError $e) {
        return ['success' => false, 'errorMsg' => $e->getMessage()];
    }
}

/** The link of the server list. xWHM asks for the administrator's own sign-in. */
function xpanel_AdminLink(array $params)
{
    $url = htmlspecialchars(Client::panelUrl($params, (int) ($params['serverport'] ?? 0) ?: 2087), ENT_QUOTES);
    return '<a href="' . $url . '" target="_blank" rel="noopener">xWHM</a>';
}

/** The accounts of the server, or a failure: Sync Accounts ends the services a short list misses. */
function xpanel_accounts(array $params): array
{
    $accounts = Client::fromParams($params)->call('ListAccounts')['accounts'] ?? null;
    if (!is_array($accounts)) {
        throw new ClientError(Client::text('errorList'));
    }
    return $accounts;
}

function xpanel_ListAccounts(array $params)
{
    try {
        $accounts = xpanel_accounts($params);
    } catch (ClientError $e) {
        return ['success' => false, 'error' => $e->getMessage()];
    }
    return [
        'success' => true,
        'accounts' => array_map(fn (array $account) => [
            'email' => (string) $account['email'],
            'username' => $account['username'],
            'domain' => $account['domain'],
            'uniqueIdentifier' => $account['username'],
            'product' => (string) $account['package'],
            'primaryip' => (string) $account['ip'],
            'created' => gmdate('Y-m-d H:i:s', strtotime($account['createdAt'])),
            'status' => $account['status'] === 'active'
                ? \WHMCS\Service\Status::ACTIVE
                : \WHMCS\Service\Status::SUSPENDED,
        ], $accounts),
    ];
}

/** Saves what each account uses, in megabytes. A value the server has not measured stays as it was. */
function xpanel_UsageUpdate(array $params)
{
    try {
        $accounts = xpanel_accounts($params);
    } catch (ClientError $e) {
        return $e->getMessage();
    }
    foreach ($accounts as $account) {
        $usage = ['disklimit' => (int) $account['diskLimitMb'], 'bwlimit' => (int) $account['trafficLimitMb']];
        foreach (['diskusage' => 'diskBytes', 'bwusage' => 'trafficBytes'] as $column => $key) {
            if ($account[$key] !== null) {
                $usage[$column] = (int) round($account[$key] / 1048576);
            }
        }
        if (isset($usage['diskusage']) || isset($usage['bwusage'])) {
            $usage['lastupdate'] = Capsule::raw('now()');
        }
        Capsule::table('tblhosting')
            ->where('server', $params['serverid'])
            ->where('username', $account['username'])
            ->update($usage);
    }
    return 'success';
}

/** What the customer sees of the service. It reads what WHMCS saved and asks the server nothing. */
function xpanel_ClientArea(array $params)
{
    $service = Capsule::table('tblhosting')->where('id', $params['serviceid'])->first();
    $meter = fn ($used, $limit) => [
        'used' => xpanel_size((int) $used),
        'limit' => (int) $limit > 0 ? xpanel_size((int) $limit) : null,
        'percent' => (int) $limit > 0 ? min(100, (int) round((int) $used / (int) $limit * 100)) : null,
    ];
    $measured = (string) ($service->lastupdate ?? '');
    return [
        'tabOverviewModuleOutputTemplate' => 'templates/clientarea.tpl',
        'templateVariables' => [
            'xpanelText' => Client::texts(),
            'xpanelActive' => ($service->domainstatus ?? '') === 'Active',
            'xpanelSignIn' => 'clientarea.php?action=productdetails&id=' . (int) $params['serviceid'] . '&dosinglesignon=1',
            'xpanelWebmail' => Client::panelUrl($params, 2096),
            'xpanelServer' => $params['serverhostname'],
            'xpanelUsername' => $params['username'],
            'xpanelDomain' => $params['domain'],
            'xpanelMeasured' => (int) $measured > 0 ? substr($measured, 0, 16) : null,
            'xpanelMeters' => [
                'disk' => $meter($service->diskusage ?? 0, $service->disklimit ?? 0),
                'traffic' => $meter($service->bwusage ?? 0, $service->bwlimit ?? 0),
            ],
        ],
    ];
}

function xpanel_size(int $megabytes): string
{
    return $megabytes < 1024 ? "$megabytes MB" : round($megabytes / 1024, 1) . ' GB';
}
