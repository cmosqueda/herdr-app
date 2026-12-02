ALTER TABLE `tasks` ADD COLUMN `risk_factors` TEXT;
--> statement-breakpoint
ALTER TABLE `tasks` ADD COLUMN `risk_source` TEXT DEFAULT 'caller' NOT NULL;
