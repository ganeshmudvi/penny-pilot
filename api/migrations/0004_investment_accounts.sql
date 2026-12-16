-- Investment accounts hold what you have put in (SIPs, RDs and similar): money moved there is a transfer, never spending.
ALTER TABLE accounts DROP CONSTRAINT accounts_type_check;
ALTER TABLE accounts ADD CONSTRAINT accounts_type_check CHECK (type IN ('cash','bank','credit_card','wallet','savings','investment'));
