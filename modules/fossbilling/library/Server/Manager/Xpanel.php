<?php

/**
 * FOSSBilling server manager for xPanel: hosting accounts and sign-in, through the billing connection
 * of the server (xWHM, Billing systems). The name of a hosting plan in FOSSBilling is the name of a
 * plan on the server, or one the panel maps to it.
 */

declare(strict_types=1);

use Xpanel\Billing\Client;
use Xpanel\Billing\ClientError;

require_once dirname(__DIR__) . '/Xpanel/Client.php';

class Server_Manager_Xpanel extends Server_Manager
{
    public static function getForm(): array
    {
        $texts = self::texts();
        return [
            'label' => $texts['name'],
            'form' => [
                'credentials' => [
                    'fields' => [
                        [
                            'name' => 'accesshash',
                            'type' => 'password',
                            'label' => $texts['token'],
                            'placeholder' => $texts['tokenHint'],
                            'required' => true,
                            'secret' => true,
                        ],
                    ],
                ],
            ],
        ];
    }

    /** Every text of the module in the language FOSSBilling shows this visitor. */
    private static function texts(): array
    {
        static $texts = [];
        $locale = (string) ($_COOKIE['fossbilling_locale'] ?? $_COOKIE['fb_locale'] ?? $_COOKIE['BBLANG'] ?? '');
        $language = str_starts_with($locale, 'ar') ? 'ar' : 'en';
        return $texts[$language] ??= require dirname(__DIR__) . "/Xpanel/$language.php";
    }

    /** Runs one action. The client checks the certificate always, whatever the server's settings say. */
    private function send(string $action, array $fields = []): array
    {
        return $this->ask(fn (Client $client) => $client->call($action, $fields));
    }

    private function ask(\Closure $question): array
    {
        // Earlier ones take the username of an account from the customer's order. A preview calls itself 0.0.1.
        $version = defined('FOSSBilling\Version::VERSION') ? \FOSSBilling\Version::VERSION : '0.0.1';
        if ($version !== '0.0.1' && version_compare($version, '0.8.6', '<')) {
            throw new Server_Exception(self::texts()['errorOldSystem']);
        }
        try {
            return $question(new Client(
                (string) $this->_config['host'],
                (int) $this->_config['port'],
                (string) $this->_config['accesshash'],
                'fossbilling',
                self::texts(),
                function (string $action, array $sent, array $answer, bool $done): void {
                    $said = $done ? 'ok' : json_encode($answer, JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE);
                    $this->getLog()?->info("xPanel $action " . ($sent['username'] ?? '') . ": $said");
                }
            ));
        } catch (ClientError $e) {
            throw new Server_Exception($e->getMessage());
        }
    }

    /**
     * How every call names its account: the panel checks that the domain is the account's own.
     * FOSSBilling keeps a username once the account is made, so a service without one has no account.
     */
    private function named(Server_Account $account): array
    {
        if ((string) $account->getUsername() === '') {
            throw new Server_Exception(self::texts()['errorNoUsername']);
        }
        return ['username' => $account->getUsername(), 'domain' => (string) $account->getDomain()];
    }

    public function generateUsername(string $domain): string
    {
        return Client::username($domain);
    }

    public function getLoginUrl(?Server_Account $account): string
    {
        return $account instanceof Server_Account
            ? $this->send('SignIn', $this->named($account))['url']
            : Client::panelUrl((string) $this->_config['host'], 2083);
    }

    public function getResellerLoginUrl(?Server_Account $account): string
    {
        return Client::panelUrl((string) $this->_config['host'], (int) $this->_config['port'] ?: Client::PORT);
    }

    public function testConnection(): bool
    {
        $this->send('TestConnection');
        return true;
    }

    public function createAccount(Server_Account $account): bool
    {
        if ($account->getReseller()) {
            throw new Server_Exception(self::texts()['errorReseller']);
        }
        $this->send('CreateAccount', $this->named($account) + [
            'password' => $account->getPassword(),
            'package' => $account->getPackage()->getName(),
            'email' => (string) $account->getClient()?->getEmail(),
        ]);
        return true;
    }

    public function synchronizeAccount(Server_Account $account): Server_Account
    {
        $named = $this->named($account);
        foreach ($this->ask(fn (Client $client) => $client->accounts()) as $listed) {
            if ($listed['username'] === $named['username'] && strcasecmp($listed['domain'], $named['domain']) === 0) {
                return (clone $account)
                    ->setUsername($listed['username'])
                    ->setSuspended($listed['status'] !== 'active')
                    ->setIp($listed['ip'] ?? $account->getIp());
            }
        }
        throw new Server_Exception(self::texts()['errorNoAccount']);
    }

    public function suspendAccount(Server_Account $account): bool
    {
        $this->send('SuspendAccount', $this->named($account));
        return true;
    }

    public function unsuspendAccount(Server_Account $account): bool
    {
        $this->send('UnsuspendAccount', $this->named($account));
        return true;
    }

    public function cancelAccount(Server_Account $account): bool
    {
        // A refused order is deleted through this call too, and no account was made for it.
        if ((string) $account->getUsername() === '') {
            return true;
        }
        $this->send('TerminateAccount', $this->named($account));
        return true;
    }

    public function changeAccountPackage(Server_Account $account, Server_Package $package): bool
    {
        $this->send('ChangePackage', $this->named($account) + ['package' => $package->getName()]);
        return true;
    }

    public function changeAccountPassword(Server_Account $account, string $newPassword): bool
    {
        $this->send('ChangePassword', $this->named($account) + ['password' => $newPassword]);
        return true;
    }

    public function changeAccountUsername(Server_Account $account, string $newUsername): never
    {
        throw new Server_Exception(self::texts()['errorInPanel']);
    }

    public function changeAccountDomain(Server_Account $account, string $newDomain): never
    {
        throw new Server_Exception(self::texts()['errorInPanel']);
    }

    public function changeAccountIp(Server_Account $account, string $newIp): never
    {
        throw new Server_Exception(self::texts()['errorInPanel']);
    }
}
