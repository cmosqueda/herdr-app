CREATE TABLE `project_overviews` (
	`project_id` integer PRIMARY KEY NOT NULL,
	`summary` text DEFAULT '' NOT NULL,
	`keywords` text DEFAULT '[]' NOT NULL,
	`centroid` blob,
	`centroid_dim` integer,
	`generated_at` integer,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade
);
