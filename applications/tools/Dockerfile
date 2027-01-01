# The site an application is tried on: Apache with PHP, run as one ordinary user, as on a panel.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      apache2 libapache2-mod-php8.4 php8.4-cli php8.4-apcu php8.4-bcmath php8.4-bz2 php8.4-curl php8.4-gd \
      php8.4-imagick php8.4-intl php8.4-ldap php8.4-mbstring php8.4-mysql php8.4-redis php8.4-soap \
      php8.4-xml php8.4-zip ca-certificates mariadb-client tar unzip bzip2 xz-utils \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --shell /bin/bash shop \
 && install -d -o shop -g shop /home/shop/public_html \
 && a2enmod rewrite headers env dir mime expires >/dev/null \
 && sed -i 's/^export APACHE_RUN_\(USER\|GROUP\)=.*/export APACHE_RUN_\1=shop/' /etc/apache2/envvars \
 && printf '%s\n' '<VirtualHost *:80>' 'ServerName shop.test' 'DocumentRoot ${SERVED}' \
      '<Directory /home/shop/>' 'Options FollowSymLinks' 'AllowOverride All' 'Require all granted' '</Directory>' \
      '</VirtualHost>' > /etc/apache2/sites-available/000-default.conf \
 && printf '%s\n' 'memory_limit=512M' 'max_input_vars=5000' 'upload_max_filesize=64M' 'post_max_size=64M' 'max_execution_time=300' \
      > /etc/php/8.4/apache2/conf.d/99-site.ini \
 && echo 'disable_functions=${REFUSED_FUNCTIONS}' >> /etc/php/8.4/apache2/conf.d/99-site.ini
ENV SERVED=/home/shop/public_html
CMD ["apachectl", "-D", "FOREGROUND"]
