imanari "0.1";

app bookmarks {
  targets = [web];

  identity development {
    mode = local_dev;
  }

  entity Bookmark {
    owner_field = owner;

    field title {
      type = Text;
      min_length = 1;
      max_length = 120;
    }

    field url {
      type = Text;
      min_length = 8;
      max_length = 2000;
    }

    field slug {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    field owner {
      type = UUID;
    }
  }

  extension slugify {
    isolation = wasm;
    returns = Text;

    input title {
      type = Text;
    }
  }

  extension is_https {
    isolation = wasm;
    returns = Bool;

    input url {
      type = Text;
    }
  }

  action save_bookmark {
    kind = insert;
    entity = Bookmark;
    access = signed_in;

    input title {
      type = Text;
      min_length = 1;
      max_length = 120;
    }

    input url {
      type = Text;
      min_length = 8;
      max_length = 2000;
    }

    require https_only {
      check = is_https(@input.url);
      message = "Use an https:// link.";
    }

    require has_slug {
      check = slugify(@input.title) != "";
      message = "The title needs at least one letter or digit.";
    }

    set = {
      title: @input.title,
      url: @input.url,
      slug: slugify(@input.title),
      owner: @actor.id,
    };
  }

  action list_bookmarks {
    kind = list;
    entity = Bookmark;
    access = signed_in;
  }

  screen bookmarks {
    route = "/";
    title = "Bookmarks";
    query = list_bookmarks;

    form new_bookmark {
      submit = save_bookmark;

      input title {
        label = "Title";
        placeholder = "Rust release notes";
      }

      input url {
        label = "Link";
        placeholder = "https://blog.rust-lang.org";
      }
    }

    list all {
      source = @query.items;
      fields = [title, slug, url];
    }
  }

  runtime local {
    bind = "127.0.0.1";
    port = 7334;
    database = ".nari/app.db";
    request_limit_bytes = 65536;
    request_timeout_ms = 5000;
  }

  recovery backend_process {
    target = backend;
    max_restarts = 3;
    window_seconds = 60;
    backoff_ms = [100, 500, 2000];
    after_exhaustion = stop;
  }

  repair local_candidate {
    mode = isolated;
    max_attempts = 0;
    editable_actions = [];
    automatic_release = false;
  }
}
