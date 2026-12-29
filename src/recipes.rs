use std::collections::HashMap;
use std::collections::hash_map::Entry;

use futures_util::stream::TryStreamExt;
use sqlx::SqlitePool;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard};
use tracing::{error, warn};

use crate::error::Error;
use crate::id::to_id_string;
use crate::recipe::RawRecipe;

#[expect(clippy::needless_pass_by_value)]
pub fn handle_db_error(e: sqlx::Error) -> Error {
    error!("Database action failed: {e}");
    Error::Internal
}

pub(crate) struct RecipesIo(SqlitePool);

impl RecipesIo {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self(pool)
    }
}

pub(crate) struct Write {
    id: String,
    content: String,
}

pub(crate) struct Delete {
    id: String,
}

impl RecipesIo {
    pub(crate) fn prepare_write(id: &str, recipe: &RawRecipe) -> Write {
        let content = serde_json::to_string(&recipe).unwrap();
        Write {
            id: id.to_owned(),
            content,
        }
    }

    pub(crate) fn prepare_delete(id: &str) -> Delete {
        Delete { id: id.to_owned() }
    }

    pub(crate) async fn write(&mut self, Write { id, content }: &Write) -> Result<(), Error> {
        sqlx::query!(
            "INSERT INTO recipes (id, content) VALUES ($1, $2) ON CONFLICT (id) DO UPDATE SET content=content",
            id,
            content
        ).execute(&self.0).await.map(|_| ()).map_err(handle_db_error)
    }

    pub(crate) async fn delete(&mut self, Delete { id }: &Delete) -> Result<(), Error> {
        sqlx::query!("DELETE FROM recipes WHERE id = $1", id)
            .execute(&self.0)
            .await
            .map(|_| ())
            .map_err(handle_db_error)
    }
}

pub struct Recipes {
    recipes: RwLock<HashMap<String, RawRecipe>>,
    io: Mutex<RecipesIo>,
}

impl Recipes {
    pub async fn new(pool: SqlitePool) -> Recipes {
        let mut rows = sqlx::query!("SELECT id, content FROM recipes").fetch(&pool);
        let mut recipes = HashMap::new();
        while let Some(row) = rows
            .try_next()
            .await
            .unwrap_or_else(|e| panic!("Failed to read recipe from database: {e}"))
        {
            let recipe: RawRecipe = serde_json::from_str(&row.content).unwrap();
            let id = to_id_string(&recipe.name);
            if id != row.id {
                warn!(
                    "Recipe {:?} has database id {:?} that does not fit its id {id:?}",
                    recipe.name, row.id
                );
            }
            recipes.insert(id, recipe);
        }
        drop(rows);
        Recipes {
            recipes: RwLock::new(recipes),
            io: Mutex::new(RecipesIo::new(pool)),
        }
    }

    pub async fn list(&self) -> RwLockReadGuard<'_, HashMap<String, RawRecipe>> {
        self.recipes.read().await
    }

    pub async fn get(&self, id: &str) -> Result<RawRecipe, Error> {
        let recipes = self.recipes.read().await;
        recipes.get(id).cloned().ok_or(Error::NotFound)
    }

    pub async fn create(&self, id: String, recipe: RawRecipe) -> Result<(), Error> {
        let mut io = self.io.lock().await;
        let write = RecipesIo::prepare_write(&id, &recipe);
        let mut recipes = self.recipes.write().await;
        match recipes.entry(id) {
            Entry::Occupied(_) => {
                return Err(Error::AlreadyExists);
            }
            Entry::Vacant(e) => {
                e.insert(recipe);
                drop(recipes);
                io.write(&write).await?;
            }
        }
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<(), Error> {
        let mut io = self.io.lock().await;
        let delete = RecipesIo::prepare_delete(id);
        let mut recipes = self.recipes.write().await;
        recipes.remove(id).ok_or(Error::NotFound)?;
        io.delete(&delete).await
    }

    pub async fn replace(&self, id: &str, new_id: String, recipe: RawRecipe) -> Result<(), Error> {
        let mut io = self.io.lock().await;
        let write = RecipesIo::prepare_write(&new_id, &recipe);
        let delete = RecipesIo::prepare_delete(id);
        let mut recipes = self.recipes.write().await;
        match recipes.entry(new_id) {
            Entry::Occupied(mut e) => {
                if id == e.key() {
                    e.insert(recipe);
                    drop(recipes);
                    io.write(&write).await?;
                } else {
                    return Err(Error::AlreadyExists);
                }
            }
            Entry::Vacant(e) => {
                e.insert(recipe);
                recipes.remove(id);
                drop(recipes);
                io.write(&write).await?;
                io.delete(&delete).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use sqlx::SqlitePool;

    use crate::recipe::{Ingredient, IngredientsSection, RawRecipe};
    use crate::recipes::Recipes;

    #[sqlx::test]
    async fn test_read_write(pool: SqlitePool) {
        let recipes = Recipes::new(pool.clone()).await;

        assert_eq!(&*recipes.list().await, &HashMap::new());

        let recipe = RawRecipe {
            name: "test 1".to_string(),
            description: "b".to_string(),
            ingredients_sections: vec![IngredientsSection {
                heading: "f".to_string(),
                ingredients: vec![Ingredient {
                    name: "g".to_string(),
                    amount: "h".to_string(),
                    unit: Some("i".to_string()),
                }],
            }],
            instructions: "d".to_string(),
            source: "e".to_string(),
            categories: vec![],
        };
        recipes
            .create("test-1".to_string(), recipe.clone())
            .await
            .unwrap();
        assert_eq!(
            &recipes
                .list()
                .await
                .iter()
                .map(|(k, v)| (k.as_str(), v.name.as_str()))
                .collect::<Vec<_>>(),
            &[("test-1", "test 1")]
        );
        assert_eq!(recipes.recipes.read().await.get("test-1"), Some(&recipe));

        {
            let recipes = Recipes::new(pool.clone()).await;
            assert_eq!(
                &recipes
                    .list()
                    .await
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.name.as_str()))
                    .collect::<Vec<_>>(),
                &[("test-1", "test 1")]
            );
        }

        recipes.delete("test-1").await.unwrap();

        {
            let recipes = Recipes::new(pool.clone()).await;
            assert_eq!(&*recipes.list().await, &HashMap::new());
        }
    }
}
