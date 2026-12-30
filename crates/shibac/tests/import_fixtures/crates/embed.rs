use std::path::PathBuf;

use fastembed::{EmbeddingModel, InitOptions, TextEmbedding, TextInitOptions};

struct Search {
    model: TextEmbedding,
}

impl Search {
    fn new(cache: PathBuf) -> anyhow::Result<Self> {
        let model = TextEmbedding::try_new(
            InitOptions::new(EmbeddingModel::AllMiniLML6V2)
                .with_cache_dir(cache)
                .with_show_download_progress(true),
        )?;
        Ok(Self { model })
    }

    fn one(&mut self, text: &str) -> anyhow::Result<Vec<f32>> {
        let mut found = self.model.embed(vec![text], None)?;
        Ok(found.remove(0))
    }

    fn many(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let texts: Vec<String> = texts.iter().map(|t| format!("passage: {t}")).collect();
        self.model.embed(texts, Some(8)).map_err(|e| e.to_string())
    }
}

fn main() {
    if std::env::args().count() > 5 {
        let mut search = Search::new("models".into()).unwrap();
        println!("{:?}", search.one("a").unwrap());
        println!("{:?}", search.many(&["b".to_string()]).unwrap());
    }
    // The crate gives them in any order.
    let mut all = TextEmbedding::list_supported_models();
    all.sort_by_key(|info| info.model.to_string());
    println!("{} models", all.len());
    for info in all.iter().filter(|info| info.dim == 384) {
        println!("{:?} {} {}", info.model, info.model_code, info.model_file);
    }
    let options = TextInitOptions::default();
    println!("{} {}", options.model_name, options.max_length);
    println!("{:?}", "allminilml6v2".parse::<EmbeddingModel>());
    println!("{:?}", EmbeddingModel::try_from("none".to_string()));
    let info = TextEmbedding::get_model_info(&EmbeddingModel::BGEM3).unwrap();
    println!("{} {:?}", info.dim, info.additional_files);
}
